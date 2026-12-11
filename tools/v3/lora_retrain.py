"""Unified Self-Improvement Engine for v3 Multi-LoRA & Failure/Preference Critic:
Gathers user-curated images across `.png`, `.webp`, `.jpg`, `.jpeg` from checked sorted folders
(`_Keep` / root `Pass` / `_Trash`) plus optional central `_Keep` / `tag screening` folders directly
from ComfyView's SQLite `v3` library database with on-disk image metadata parsing fallback (zero
`requests_*.jsonl`, zero `preference-lab.exe`, zero hardcoded drive paths).

Supports partial-split cold-start retraining on top of the frozen taste-free Danbooru Base Model
(`LoRA_ts`, `LoRA_keep` SFT + `Keep > Pass` DPO, `LoRA_fail`), thresholded user-only
`FailurePreferenceCritic` / optional CUDA `QwenReranker`, an offline safety gate (holdout NLL/AUC +
100 simulated prompts), and atomic promotion into `%APPDATA%` with backup snapshots and 1-click rollback.
"""
import argparse
import collections
from contextlib import contextmanager
import datetime
import gc
import glob
import hashlib
import json
import math
import os
import random
import re
import shutil
import sqlite3
import struct
import sys
import time
import urllib.error
import urllib.request
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
EXP = os.path.normpath(os.path.join(TOOLS, "..", "experiments"))
for _p in (TOOLS, os.path.join(EXP, "multicast"), os.path.join(EXP, "autoloop"), os.path.join(EXP, "py")):
    if os.path.isdir(_p) and _p not in sys.path:
        sys.path.insert(0, _p)

from v3.lm import CAST_TAGS, GIVEN, SPECIAL, encode, refine_facets, save_atomic  # noqa: E402
from v3.lora_lm import LoRAAdapter, MultiLoRAGPT, loss_of, make_batches, suite_line, train_lora, train_lora_dpo  # noqa: E402
from v3.loop import sorted_renders, where  # noqa: E402
from v3.store import (  # noqa: E402
    DATA,
    _active_app_data_dir,
    _active_data_dir,
    batch,
    clean_raw_prompt,
    connect,
    connection,
    default_kb_paths,
    is_isolated_data_env,
    resolve_active_suite_dir,
    resolve_base_suite_dir,
    sha1,
    tags_of,
    vocab_hash_of,
)

OUTPUT = (
    os.environ.get("COMFYVIEW_COMFY_OUTPUT")
    or os.environ.get("COMFYVIEW_OUTPUT_DIR")
    or ""
)
COMFY = (os.environ.get("COMFYVIEW_COMFY_URL") or "http://127.0.0.1:8188").rstrip("/")
NEAR = 0.6
IMAGE_EXTS = (".png", ".webp", ".jpg", ".jpeg")
EXCLUDED_TOP = {"_keep", "_trash", "tag screening", "auto screening"}

MIN_SPLIT_ROWS = 4
MIN_DPO_PAIRS = 12
MIN_CRITIC_KEEP = 8
MIN_CRITIC_TRASH = 8
MIN_CRITIC_TOTAL = 20

TASKS = {
    "ts": ({"ts": 1.0, "keep": 0.0, "fail": 0.0}, 20, 1.5e-3, False),
    "keep": ({"ts": 0.0, "keep": 1.0, "fail": 0.0}, 20, 1.5e-3, False),
    "fail": ({"ts": 0.0, "keep": 0.0, "fail": -1.0}, 15, 1.5e-3, True),
}
SUITE_MANAGED = (
    "corpus.json",
    "best.pt",
    "lora_ts.pt",
    "lora_keep.pt",
    "lora_fail.pt",
    "policy.json",
    "active_meta.json",
)
CUDA_FALLBACK_DEVICE_LABEL = "cpu (CUDA driver fallback)"


def _active_v3_db_path():
    return os.environ.get("COMFYVIEW_V3_DB", "").strip() or os.path.join(_active_data_dir(), "v3.sqlite")


def _active_user_suite_dir(suite_dir=None):
    return suite_dir or os.path.join(_active_data_dir(), "lm_lora_suite")


def _active_next_dir(user_suite_dir):
    return user_suite_dir + "_next"


def _active_output_root():
    return (
        os.environ.get("COMFYVIEW_COMFY_OUTPUT", "").strip()
        or os.environ.get("COMFYVIEW_OUTPUT_DIR", "").strip()
        or ""
    )


def _default_comfyview_db():
    env_db = os.environ.get("COMFYVIEW_DB", "").strip()
    if env_db:
        return env_db
    app_root = _active_app_data_dir()
    v3_db = os.path.join(app_root, ".image_manager_v3.db")
    if os.path.exists(v3_db):
        return v3_db
    v2_db = os.path.join(app_root, ".image_manager_v2.db")
    if os.path.exists(v2_db):
        return v2_db
    return v3_db


def _is_isolated_data_env():
    return is_isolated_data_env()


def _default_kb_paths():
    return default_kb_paths()


def _resolve_scan_roots(output_root=None, scan_roots=None):
    raw_list = []
    if scan_roots is not None:
        raw_list.extend(scan_roots)
    elif output_root is not None:
        if str(output_root).strip():
            raw_list.append(output_root)
    else:
        env_out = _active_output_root()
        if env_out:
            raw_list.append(env_out)

    out = []
    seen = set()
    for r in raw_list:
        s = str(r).strip() if r is not None else ""
        if not s:
            continue
        key = norm_path(s).rstrip("/").lower()
        if key and key not in seen:
            seen.add(key)
            out.append(s)
    return out


def _make_unique_subdir(parent_dir, prefix):
    os.makedirs(parent_dir, exist_ok=True)
    base = f"{prefix}_{datetime.datetime.now():%Y%m%d_%H%M%S_%f}"
    name = base
    path = os.path.join(parent_dir, name)
    suffix = 1
    while True:
        try:
            os.makedirs(path, exist_ok=False)
            return name, path
        except FileExistsError:
            name = f"{base}_{suffix}"
            path = os.path.join(parent_dir, name)
            suffix += 1


def norm_path(p):
    return os.path.normpath(p).replace("\\", "/")


def _is_supported_image(name):
    return name.lower().endswith(IMAGE_EXTS)


@contextmanager
def isolate_stdout_for_json(enabled=True):
    """Duplicate OS FD 1 for clean JSON output while redirecting FD 1 & sys.stdout to stderr."""
    if not enabled:
        yield sys.stdout
        return
    if sys.stdout is sys.stderr:
        yield sys.stdout
        return
    try:
        fd = sys.stdout.fileno()
    except Exception:
        old = sys.stdout
        sys.stdout = sys.stderr
        try:
            yield old
        finally:
            sys.stdout = old
        return
    if fd != 1:
        old = sys.stdout
        sys.stdout = sys.stderr
        try:
            yield old
        finally:
            sys.stdout = old
        return
    sys.stdout.flush()
    proto_fd = os.dup(1)
    os.set_inheritable(proto_fd, False)
    os.dup2(2, 1)
    old_stdout = sys.stdout
    sys.stdout = sys.stderr
    proto_out = os.fdopen(proto_fd, "w", encoding="utf-8", buffering=1)
    try:
        yield proto_out
    finally:
        try:
            proto_out.flush()
        finally:
            os.dup2(proto_fd, 1)
            sys.stdout = old_stdout
            proto_out.close()


def emit_progress(pct, stage, enabled=True, progress_cb=None):
    if progress_cb is not None:
        progress_cb(float(pct), str(stage))
    if enabled:
        print(f"PROGRESS {int(round(pct))} {stage}", file=sys.stderr, flush=True)


def comfy_status():
    """Return ('unreachable' | 'idle' | 'busy')."""
    try:
        with urllib.request.urlopen(COMFY + "/queue", timeout=3) as resp:
            q = json.loads(resp.read())
        if not q.get("queue_running") and not q.get("queue_pending"):
            return "idle"
        return "busy"
    except Exception as exc:
        if not isinstance(exc, (OSError, TimeoutError, urllib.error.URLError)):
            print(f"! comfy_status unexpected error: {exc}", file=sys.stderr, flush=True)
        return "unreachable"


def free_comfy():
    """Unload ComfyUI models so LoRA/critic training can use GPU memory when ComfyUI is idle."""
    try:
        req = urllib.request.Request(
            COMFY + "/free",
            json.dumps({"unload_models": True, "free_memory": True}).encode(),
            {"Content-Type": "application/json"},
        )
        with urllib.request.urlopen(req, timeout=10) as resp:
            resp.read()
        return True
    except Exception as exc:
        print(f"! free_comfy skipped ({exc})", file=sys.stderr, flush=True)
        return False


def _resolve_device_with_fallback(requested):
    import torch
    st = comfy_status()
    if requested == "cpu":
        return "cpu", st, None
    if requested == "cuda":
        if not torch.cuda.is_available():
            raise RuntimeError("CUDA requested, but PyTorch CUDA is unavailable")
        if st == "busy":
            raise RuntimeError("ComfyUI is actively rendering: wait until idle or pass --device auto/cpu")
        if st == "idle":
            free_comfy()
        return "cuda", st, None
    # auto
    try:
        has_cuda = bool(torch.cuda.is_available())
    except (RuntimeError, AssertionError) as exc:
        print(f"! CUDA availability check failed ({exc}); falling back to cpu", file=sys.stderr, flush=True)
        return "cpu", st, str(exc) or type(exc).__name__
    if not has_cuda or st == "busy":
        return "cpu", st, None
    if st == "idle":
        free_comfy()
    try:
        _probe = torch.zeros(1, device="cuda")
        del _probe
    except (RuntimeError, AssertionError) as exc:
        print(f"! CUDA initialization failed ({exc}); falling back to cpu", file=sys.stderr, flush=True)
        try:
            torch.cuda.empty_cache()
            torch.cuda.ipc_collect()
        except Exception:
            pass
        return "cpu", st, str(exc) or type(exc).__name__
    return "cuda", st, None


def resolve_device(requested):
    dev, st, _ = _resolve_device_with_fallback(requested)
    return dev, st


def v3_rounds(con):
    return sorted({r for r, in con.execute(
        "SELECT DISTINCT json_extract(payload, '$.round') FROM job WHERE kind = 'render'") if r})


def _count_images(folder):
    n = 0
    latest = 0.0
    if not folder or not os.path.isdir(folder):
        return 0, 0.0
    try:
        with os.scandir(folder) as it:
            for entry in it:
                if entry.is_file() and _is_supported_image(entry.name):
                    n += 1
                    try:
                        mt = entry.stat().st_mtime
                        if mt > latest:
                            latest = mt
                    except OSError:
                        pass
    except OSError:
        return 0, 0.0
    return n, latest


def discover_folders(con, output_root=None, scan_roots=None):
    """Discover candidate curated folders across configured scan roots (training root + Authorized Library Folders)
    and merge completion marks from `sorted_folder`."""
    marked = {
        norm_path(p).rstrip("/").lower(): {"marked_at": ma, "n_keep": nk, "n_pass": np_, "n_trash": nt}
        for p, ma, nk, np_, nt in con.execute(
            "SELECT path, marked_at, n_keep, n_pass, n_trash FROM sorted_folder"
        ).fetchall()
    }
    roots = _resolve_scan_roots(output_root=output_root, scan_roots=scan_roots)
    candidates = []
    for root in roots:
        if not os.path.isdir(root):
            continue
        has_keep_dir = os.path.isdir(os.path.join(root, "_Keep"))
        has_trash_dir = os.path.isdir(os.path.join(root, "_Trash"))
        if has_keep_dir or has_trash_dir:
            is_comfy_central = (
                os.path.isdir(os.path.join(root, "auto screening"))
                or os.path.isdir(os.path.join(root, "tag screening"))
            )
            if not is_comfy_central or _count_images(root)[0] > 0 or _count_images(os.path.join(root, "_Trash"))[0] > 0:
                lbl = os.path.basename(os.path.normpath(root)) or norm_path(root)
                candidates.append((lbl, root))
        try:
            with os.scandir(root) as it:
                for e in it:
                    if e.is_dir() and e.name.lower() not in EXCLUDED_TOP:
                        candidates.append((e.name, e.path))
        except OSError:
            pass
        for sub in ("v3auto", "v3eval"):
            parent = os.path.join(root, "auto screening", sub)
            if os.path.isdir(parent):
                try:
                    with os.scandir(parent) as it:
                        for e in it:
                            if e.is_dir() and e.name.lower() not in ("_keep", "_trash"):
                                candidates.append((f"{sub}/{e.name}", e.path))
                except OSError:
                    pass

    seen = set()
    rows = []
    for label, path in candidates:
        np_str = norm_path(path)
        np_lower = np_str.rstrip("/").lower()
        if np_lower in seen:
            continue
        seen.add(np_lower)
        n_root, mt0 = _count_images(path)
        n_keep, mt1 = _count_images(os.path.join(path, "_Keep"))
        n_trash, mt2 = _count_images(os.path.join(path, "_Trash"))
        if n_root + n_keep + n_trash == 0:
            continue
        try:
            dir_mt = os.path.getmtime(path)
        except OSError:
            dir_mt = 0.0
        modified = max(mt0, mt1, mt2, dir_mt)
        m = marked.get(np_lower)
        rows.append({
            "path": np_str,
            "label": label,
            "n_root": n_root,
            "n_keep": n_keep,
            "n_trash": n_trash,
            "done": m is not None,
            "marked_at": m["marked_at"] if m else None,
            "modified": modified,
        })
    rows.sort(key=lambda r: r["modified"], reverse=True)
    return rows


# ---------------------------------------------------------------------------
# Pure-Python Multi-Format Image Metadata Prompt Extraction (PNG / JPEG / WebP)
# ---------------------------------------------------------------------------

_A1111_SPLIT_RX = re.compile(r"\r?\n(?:Negative prompt:|Steps:)", re.IGNORECASE)
_COMFY_JSON_NAN_RX = re.compile(r"\b(?:NaN|Infinity|-Infinity)\b")


def _extract_a1111_positive(raw_text):
    if not raw_text:
        return ""
    text = raw_text.strip()
    if text.startswith("{"):
        parsed = _extract_comfy_prompt_json(text)
        if parsed:
            return parsed
    parts = _A1111_SPLIT_RX.split(text, maxsplit=1)
    return parts[0].strip()


def _resolve_comfy_text_node(graph, node_ref, depth=0):
    if depth > 8 or not isinstance(node_ref, (list, tuple)) or not node_ref:
        return ""
    nid = str(node_ref[0])
    node = graph.get(nid)
    if not isinstance(node, dict):
        return ""
    inputs = node.get("inputs") or {}
    for key in ("text", "Text", "string", "prompt", "positive", "text_g", "text_l"):
        val = inputs.get(key)
        if isinstance(val, str) and val.strip():
            return val.strip()
        if isinstance(val, list):
            resolved = _resolve_comfy_text_node(graph, val, depth + 1)
            if resolved:
                return resolved
    for key in ("original_prompt", "conditioning", "conditioning_1"):
        val = inputs.get(key)
        if isinstance(val, list):
            resolved = _resolve_comfy_text_node(graph, val, depth + 1)
            if resolved:
                return resolved
    return ""


def _extract_comfy_prompt_json(raw_text):
    if not raw_text:
        return ""
    s = raw_text.strip()
    if s.startswith("prompt:"):
        s = s[len("prompt:"):].strip()
    if not s.startswith("{"):
        return ""
    try:
        graph = json.loads(s)
    except Exception:
        try:
            graph = json.loads(_COMFY_JSON_NAN_RX.sub("null", s))
        except Exception:
            return ""
    if not isinstance(graph, dict):
        return ""

    # 1. Follow KSampler / SamplerCustom positive conditioning link first
    for node in graph.values():
        if not isinstance(node, dict):
            continue
        ct = str(node.get("class_type") or "")
        inputs = node.get("inputs") or {}
        if "Sampler" in ct and "positive" in inputs:
            pos = _resolve_comfy_text_node(graph, inputs.get("positive"))
            if pos:
                return pos

    # 2. Fallback: first non-negative CLIPTextEncode / Text node
    candidates = []
    for node in graph.values():
        if not isinstance(node, dict):
            continue
        ct = str(node.get("class_type") or "")
        title = str((node.get("_meta") or {}).get("title") or "").lower()
        if "negative" in title or "부정" in title:
            continue
        inputs = node.get("inputs") or {}
        if "CLIPTextEncode" in ct or "Prompt" in ct or "Text" in ct:
            for key in ("text", "Text", "positive", "prompt", "text_g"):
                val = inputs.get(key)
                if isinstance(val, str) and val.strip():
                    candidates.append(val.strip())
                    break
    return candidates[0] if candidates else ""


def _parse_png_prompt(data):
    if len(data) < 8 or data[:8] != b"\x89PNG\r\n\x1a\n":
        return ""
    pos = 8
    texts = {}
    n = len(data)
    while pos + 12 <= n:
        length = struct.unpack(">I", data[pos:pos + 4])[0]
        ctype = data[pos + 4:pos + 8]
        chunk_start = pos + 8
        chunk_end = chunk_start + length
        if chunk_end + 4 > n:
            break
        chunk = data[chunk_start:chunk_end]
        pos = chunk_end + 4
        if ctype == b"tEXt":
            sep = chunk.find(b"\x00")
            if sep > 0:
                kw = chunk[:sep].decode("latin-1", errors="replace").lower()
                val = chunk[sep + 1:].decode("utf-8", errors="replace")
                texts[kw] = val
        elif ctype == b"zTXt":
            sep = chunk.find(b"\x00")
            if sep > 0 and sep + 2 <= len(chunk):
                kw = chunk[:sep].decode("latin-1", errors="replace").lower()
                try:
                    raw = zlib.decompress(chunk[sep + 2:])
                    texts[kw] = raw.decode("utf-8", errors="replace")
                except Exception:
                    pass
        elif ctype == b"iTXt":
            sep1 = chunk.find(b"\x00")
            if sep1 > 0 and sep1 + 3 <= len(chunk):
                kw = chunk[:sep1].decode("latin-1", errors="replace").lower()
                comp_flag = chunk[sep1 + 1]
                rest = chunk[sep1 + 3:]
                sep2 = rest.find(b"\x00")
                if sep2 >= 0:
                    rest2 = rest[sep2 + 1:]
                    sep3 = rest2.find(b"\x00")
                    if sep3 >= 0:
                        payload = rest2[sep3 + 1:]
                        if comp_flag == 1:
                            try:
                                payload = zlib.decompress(payload)
                            except Exception:
                                payload = b""
                        texts[kw] = payload.decode("utf-8", errors="replace")
        elif ctype == b"IEND":
            break

    if "parameters" in texts:
        pos_txt = _extract_a1111_positive(texts["parameters"])
        if pos_txt:
            return pos_txt
    if "prompt" in texts:
        pos_txt = _extract_comfy_prompt_json(texts["prompt"]) or _extract_a1111_positive(texts["prompt"])
        if pos_txt:
            return pos_txt
    for k in ("description", "comment"):
        if k in texts and texts[k].strip():
            pos_txt = _extract_a1111_positive(texts[k])
            if pos_txt:
                return pos_txt
    return ""


def _decode_user_comment(raw):
    if not raw:
        return ""
    if raw.startswith(b"ASCII\x00\x00\x00"):
        return raw[8:].decode("utf-8", errors="replace").rstrip("\x00")
    if raw.startswith(b"UNICODE\x00"):
        body = raw[8:]
        if body.startswith(b"\xff\xfe") or body.startswith(b"\xfe\xff"):
            return body.decode("utf-16", errors="replace").rstrip("\x00")
        # Heuristic: UTF-16LE vs UTF-16BE by null byte positions on ASCII range
        if len(body) >= 2 and body[0] == 0 and body[1] != 0:
            return body.decode("utf-16-be", errors="replace").rstrip("\x00")
        return body.decode("utf-16-le", errors="replace").rstrip("\x00")
    return raw.decode("utf-8", errors="replace").rstrip("\x00")


def _parse_tiff_exif_prompt(exif_bytes):
    if not exif_bytes:
        return ""
    if exif_bytes.startswith(b"Exif\x00\x00"):
        exif_bytes = exif_bytes[6:]
    if len(exif_bytes) < 8:
        return ""
    endian = exif_bytes[:2]
    if endian == b"II":
        bo = "<"
    elif endian == b"MM":
        bo = ">"
    else:
        return ""
    magic, ifd0_off = struct.unpack(bo + "HI", exif_bytes[2:8])
    if magic != 42:
        return ""

    type_sizes = {1: 1, 2: 1, 3: 2, 4: 4, 5: 8, 7: 1}

    def read_ifd(offset):
        out = {}
        if offset < 0 or offset + 2 > len(exif_bytes):
            return out
        count = struct.unpack(bo + "H", exif_bytes[offset:offset + 2])[0]
        cur = offset + 2
        for _ in range(count):
            if cur + 12 > len(exif_bytes):
                break
            tag, ftype, fcount = struct.unpack(bo + "HHI", exif_bytes[cur:cur + 8])
            val_field = exif_bytes[cur + 8:cur + 12]
            cur += 12
            unit = type_sizes.get(ftype, 1)
            total = unit * fcount
            if total <= 4:
                raw_val = val_field[:total]
            else:
                val_off = struct.unpack(bo + "I", val_field)[0]
                if val_off + total > len(exif_bytes):
                    continue
                raw_val = exif_bytes[val_off:val_off + total]
            out[tag] = (ftype, raw_val)
        return out

    ifd0 = read_ifd(ifd0_off)
    if 0x8769 in ifd0:
        _, raw_ptr = ifd0[0x8769]
        if len(raw_ptr) == 4:
            exif_off = struct.unpack(bo + "I", raw_ptr)[0]
            exif_ifd = read_ifd(exif_off)
            if 0x9286 in exif_ifd:
                txt = _decode_user_comment(exif_ifd[0x9286][1])
                pos = _extract_a1111_positive(txt)
                if pos:
                    return pos
    for tag in (0x010F, 0x010E):  # Make (ComfyView prompt), ImageDescription
        if tag in ifd0:
            txt = ifd0[tag][1].decode("utf-8", errors="replace").rstrip("\x00")
            pos = _extract_comfy_prompt_json(txt) or _extract_a1111_positive(txt)
            if pos:
                return pos
    if 0x9C9C in ifd0:  # XPComment (UTF-16LE)
        txt = ifd0[0x9C9C][1].decode("utf-16-le", errors="replace").rstrip("\x00")
        pos = _extract_a1111_positive(txt)
        if pos:
            return pos
    return ""


def _parse_jpeg_prompt(data):
    if len(data) < 4 or data[:2] != b"\xff\xd8":
        return ""
    pos = 2
    n = len(data)
    while pos + 4 <= n:
        if data[pos] != 0xFF:
            break
        while pos < n and data[pos] == 0xFF:
            pos += 1
        if pos >= n:
            break
        marker = data[pos]
        pos += 1
        if marker in (0xD8, 0xD9, 0x01) or (0xD0 <= marker <= 0xD7):
            continue
        if marker == 0xDA:  # Start of Scan
            break
        if pos + 2 > n:
            break
        seg_len = struct.unpack(">H", data[pos:pos + 2])[0]
        if seg_len < 2 or pos + seg_len > n:
            break
        seg = data[pos + 2:pos + seg_len]
        pos += seg_len
        if marker == 0xE1 and seg.startswith(b"Exif\x00\x00"):
            prompt = _parse_tiff_exif_prompt(seg[6:])
            if prompt:
                return prompt
        elif marker == 0xFE:  # COM comment
            txt = seg.decode("utf-8", errors="replace")
            prompt = _extract_a1111_positive(txt)
            if prompt:
                return prompt
    return ""


def _parse_webp_prompt(data):
    if len(data) < 12 or data[:4] != b"RIFF" or data[8:12] != b"WEBP":
        return ""
    pos = 12
    n = len(data)
    while pos + 8 <= n:
        fourcc = data[pos:pos + 4]
        csize = struct.unpack("<I", data[pos + 4:pos + 8])[0]
        cstart = pos + 8
        cend = cstart + csize
        if cend > n:
            break
        chunk = data[cstart:cend]
        pos = cend + (csize & 1)
        if fourcc == b"EXIF":
            prompt = _parse_tiff_exif_prompt(chunk)
            if prompt:
                return prompt
            txt = chunk.decode("utf-8", errors="replace")
            prompt = _extract_a1111_positive(txt)
            if prompt:
                return prompt
    return ""


def extract_prompt_from_image(file_path):
    """Extract and clean prompt tags directly from an on-disk `.png`, `.webp`, `.jpg`, or `.jpeg` file.
    Returns a list of cleaned tags (>= 4 tags) or `None` if unavailable."""
    try:
        with open(file_path, "rb") as fh:
            data = fh.read()
    except OSError:
        return None
    if len(data) < 12:
        return None
    raw = ""
    if data[:8] == b"\x89PNG\r\n\x1a\n":
        raw = _parse_png_prompt(data)
    elif data[:2] == b"\xff\xd8":
        raw = _parse_jpeg_prompt(data)
    elif data[:4] == b"RIFF" and data[8:12] == b"WEBP":
        raw = _parse_webp_prompt(data)
    if not raw:
        return None
    tags = clean_raw_prompt(raw)
    return tags if len(tags) >= 4 else None


def read_comfyview_prompts(comfy_db=None, extra_prompts=None):
    """Read image prompts strictly read-only from ComfyView's `.image_manager_v3.db`
    (`images INNER JOIN image_prompts`, falling back to legacy `.image_manager_v2.db` `images.prompt`),
    and merge optional `extra_prompts` mapping."""
    if comfy_db is None:
        comfy_db = _default_comfyview_db()
    by_path = {}
    if comfy_db and os.path.exists(comfy_db):
        ro = None
        try:
            ro = sqlite3.connect(f"file:{comfy_db}?mode=ro", uri=True, timeout=10)
            has_v3 = ro.execute(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='image_prompts'"
            ).fetchone() is not None
            if has_v3:
                sql = (
                    "SELECT i.path, p.prompt "
                    "FROM images i INNER JOIN image_prompts p ON p.image_id = i.id "
                    "WHERE p.prompt IS NOT NULL AND p.prompt != ''"
                )
            else:
                sql = "SELECT path, prompt FROM images WHERE prompt IS NOT NULL AND prompt != ''"
            for path, raw in ro.execute(sql):
                if path and raw:
                    T = clean_raw_prompt(raw)
                    if len(T) >= 4:
                        by_path[norm_path(path).lower()] = T
        except sqlite3.Error as exc:
            print(f"! read_comfyview_prompts skipped ({exc})", file=sys.stderr, flush=True)
        finally:
            if ro is not None:
                ro.close()
    if extra_prompts:
        for path, raw in extra_prompts.items():
            if not path or not raw:
                continue
            key = norm_path(path).lower()
            if isinstance(raw, (list, tuple)):
                T = clean_raw_prompt(", ".join(str(t) for t in raw))
            else:
                T = clean_raw_prompt(str(raw))
            if len(T) >= 4:
                by_path[key] = T
    return by_path


def _lookup_prompt_for_file(file_path, prompt_map, pre_move_dir=None, allow_disk_fallback=True):
    key = norm_path(file_path).lower()
    T = prompt_map.get(key) if prompt_map else None
    if not T and pre_move_dir and prompt_map:
        alt = norm_path(os.path.join(pre_move_dir, os.path.basename(file_path))).lower()
        T = prompt_map.get(alt)
    if not T and allow_disk_fallback:
        T = extract_prompt_from_image(file_path)
    return T


def _scan_folder_verdicts(con, folders, prompt_map, allow_disk_fallback=True):
    """Extract categorized records from checked `sorted_folder` entries across `.png`, `.webp`, `.jpg`, `.jpeg`."""
    out = []
    marked_rows = [norm_path(p) for p, in con.execute("SELECT path FROM sorted_folder")]
    marked_lower = {p.rstrip("/").lower(): p for p in marked_rows}

    selected_by_key = {}
    for f in folders:
        k = norm_path(f["path"]).rstrip("/").lower()
        if k in marked_lower:
            selected_by_key[k] = (f["path"], f["label"])
    # Also include checked folders stored in SQLite even if their root wasn't passed in scan_roots
    for k, orig_path in marked_lower.items():
        if k not in selected_by_key and os.path.isdir(orig_path):
            lbl = os.path.basename(os.path.normpath(orig_path)) or orig_path
            selected_by_key[k] = (orig_path, lbl)

    for fpath, label in selected_by_key.values():
        for sub, verdict in (("_Keep", "keep"), ("_Trash", "trash"), ("", "pass")):
            sub_dir = os.path.join(fpath, sub) if sub else fpath
            if not os.path.isdir(sub_dir):
                continue
            try:
                entries = list(os.scandir(sub_dir))
            except OSError:
                continue
            for entry in entries:
                if not (entry.is_file() and _is_supported_image(entry.name)):
                    continue
                T = _lookup_prompt_for_file(
                    entry.path,
                    prompt_map,
                    pre_move_dir=fpath if sub else None,
                    allow_disk_fallback=allow_disk_fallback,
                )
                if not T:
                    continue
                if "1girl" not in T and "1boy" not in T:
                    continue
                cast = "pair" if "1boy" in T else "solo"
                out.append({
                    "round": f"folder:{label}",
                    "folder": label,
                    "file": entry.path,
                    "cast": cast,
                    "all": T,
                    "tags": [t for t in T if t not in CAST_TAGS],
                    "verdict": verdict,
                })
    return out


def compute_ledger_policy(con, suite_dir, folder_records, vocab_set):
    """Match sorted outcomes against `generated_prompt` ledger + historical v3 arms to compute
    arm_stats and bounded recommended `(w_ts, w_keep)`."""
    from v3.lora_produce import load_policy
    pol = load_policy(suite_dir)

    ledger = {}
    for vh, arm in con.execute("SELECT vocab_hash, arm FROM generated_prompt"):
        ledger[vh] = arm

    stats = {"exploit": {"n": 0, "k": 0}, "explore_ts": {"n": 0, "k": 0}, "explore_novel": {"n": 0, "k": 0}}
    seen_ids = set()

    for rnd, arm, cast, text, v in sorted_renders(v3_rounds(con)):
        T = clean_raw_prompt(text)
        vh = vocab_hash_of(cast, T, vocab_set)
        mapped = None
        if vh in ledger:
            mapped = ledger[vh]
        elif arm == "lora_keep":
            mapped = "exploit"
        elif arm == "lora_ts":
            mapped = "explore_ts"
        if mapped in stats:
            uid = (mapped, vh, rnd)
            if uid not in seen_ids:
                seen_ids.add(uid)
                stats[mapped]["n"] += 1
                if v == "keep":
                    stats[mapped]["k"] += 1

    for r in folder_records:
        vh = vocab_hash_of(r["cast"], r["all"], vocab_set)
        mapped = ledger.get(vh)
        if mapped in stats:
            uid = (mapped, vh, os.path.normpath(r["file"]).lower())
            if uid not in seen_ids:
                seen_ids.add(uid)
                stats[mapped]["n"] += 1
                if r["verdict"] == "keep":
                    stats[mapped]["k"] += 1

    pol["arm_stats"] = stats
    ex_n, ts_n = stats["exploit"]["n"], stats["explore_ts"]["n"]
    ex_cfg = pol["exploit"]
    w_ts = float(ex_cfg.get("w_ts", 0.3))
    novel = float(ex_cfg.get("novel_bonus", 1.4))
    if ex_n >= 30 and ts_n >= 30:
        r_ex = stats["exploit"]["k"] / ex_n
        r_ts = stats["explore_ts"]["k"] / ts_n
        w_ts = max(0.25, min(0.70, round(0.30 + 1.5 * (r_ts - r_ex), 3)))
        novel = max(1.2, min(1.8, round(1.4 + 1.0 * (r_ts - r_ex), 3)))
    ex_cfg["w_ts"] = round(w_ts, 3)
    ex_cfg["w_keep"] = round(1.0 - w_ts, 3)
    ex_cfg["novel_bonus"] = round(novel, 3)
    return pol


def calibrate_policy(con, source_suite_dir, folder_records, vocab_set, trained_loras,
                     starting_from_base, critic_active):
    """Build calibrated `policy.json` weights for cold-start promotion or incremental retraining."""
    trained_set = set(trained_loras)
    has_ts = "ts" in trained_set
    has_keep = "keep" in trained_set
    has_fail = "fail" in trained_set
    w_ml = 0.8 if critic_active else 0.0
    w_fail = 0.6 if has_fail else 0.0

    if starting_from_base:
        if has_ts and has_keep:
            exploit = {"w_ts": 0.3, "w_keep": 0.7, "w_fail": w_fail, "w_ml_step": w_ml, "novel_bonus": 1.4}
            explore_arms = {
                "explore_ts": {"w_ts": 0.7, "w_keep": 0.3, "w_fail": w_fail, "w_ml_step": w_ml, "novel_bonus": 1.8},
                "explore_novel": {"w_ts": 0.4, "w_keep": 0.6, "w_fail": w_fail, "w_ml_step": w_ml, "novel_bonus": 2.4},
            }
        elif has_keep:
            exploit = {"w_ts": 0.0, "w_keep": 0.85, "w_fail": w_fail, "w_ml_step": w_ml, "novel_bonus": 1.2}
            explore_arms = {
                "explore_novel": {"w_ts": 0.0, "w_keep": 0.65, "w_fail": w_fail, "w_ml_step": w_ml, "novel_bonus": 2.0},
            }
        elif has_ts:
            exploit = {"w_ts": 0.85, "w_keep": 0.0, "w_fail": w_fail, "w_ml_step": w_ml, "novel_bonus": 1.2}
            explore_arms = {
                "explore_novel": {"w_ts": 0.65, "w_keep": 0.0, "w_fail": w_fail, "w_ml_step": w_ml, "novel_bonus": 2.0},
            }
        else:
            exploit = {"w_ts": 0.0, "w_keep": 0.0, "w_fail": w_fail, "w_ml_step": w_ml, "novel_bonus": 0.0}
            explore_arms = {}
        arm_stats = {"exploit": {"n": 0, "k": 0}}
        for arm_name in explore_arms:
            arm_stats[arm_name] = {"n": 0, "k": 0}
        return {"exploit": exploit, "explore_arms": explore_arms, "arm_stats": arm_stats}

    pol = compute_ledger_policy(con, source_suite_dir, folder_records, vocab_set)
    pol["exploit"]["w_ml_step"] = w_ml
    if not has_ts:
        pol["exploit"]["w_ts"] = 0.0
    for arm_cfg in pol.get("explore_arms", {}).values():
        arm_cfg["w_ml_step"] = w_ml
        if not has_ts:
            arm_cfg["w_ts"] = 0.0
    return pol


def gather(with_near=True, on_disk=True, con=None, folder_records=(), prompt_map=None, scan_roots=None):
    """Gather positive taste lines (`ts`, `keep`), trash failure lines (`fail`), and Keep>Pass rows
    exclusively from ComfyView DB, on-disk image metadata, v3 rounds, and checked sorted folders."""
    from v3.r10_round import Near

    close_con = con is None
    con = con or connect(_active_v3_db_path())
    try:
        roots = _resolve_scan_roots(scan_roots=scan_roots)
        ts = []
        keep = []
        seen_ts = set()
        seen_keep = set()

        # Optional central `tag screening` and `_Keep` under scan_roots (only when NOT already a checked root)
        checked_roots_lower = {
            norm_path(p).rstrip("/").lower()
            for p, in con.execute("SELECT path FROM sorted_folder")
        }
        for root in roots:
            if not os.path.isdir(root):
                continue
            root_lower = norm_path(root).rstrip("/").lower()
            is_comfy_central = (
                os.path.isdir(os.path.join(root, "auto screening"))
                or os.path.isdir(os.path.join(root, "tag screening"))
            )
            central_dirs = []
            ts_dir = os.path.join(root, "tag screening")
            if os.path.isdir(ts_dir):
                central_dirs.append((ts_dir, "ts", None))
            keep_dir = os.path.join(root, "_Keep")
            # Avoid double-counting a directly curated root's `_Keep` when it is only handled via `sorted_folder`
            if os.path.isdir(keep_dir) and is_comfy_central and root_lower not in checked_roots_lower:
                central_dirs.append((keep_dir, "keep", root))

            for base_dir, kind, pre_move in central_dirs:
                try:
                    for dirpath, _, filenames in os.walk(base_dir):
                        for fn in filenames:
                            if not _is_supported_image(fn):
                                continue
                            fp = os.path.join(dirpath, fn)
                            if on_disk and not os.path.exists(fp):
                                continue
                            T = _lookup_prompt_for_file(fp, prompt_map, pre_move_dir=pre_move)
                            if not T or ("1girl" not in T and "1boy" not in T):
                                continue
                            cast = "pair" if "1boy" in T else "solo"
                            if kind == "ts":
                                if (cast, tuple(T)) not in seen_ts:
                                    seen_ts.add((cast, tuple(T)))
                                    ts.append((cast, T, None))
                            else:
                                if tuple(T) not in seen_keep:
                                    seen_keep.add(tuple(T))
                                    keep.append((cast, T, "folder"))
                except OSError:
                    continue

        near = None if with_near else Near([(c, T) for c, T, _ in ts + keep])
        n_near = collections.Counter()

        # Keep / Trash / Pass from v3 rounds (if any exist in v3.sqlite)
        by_slot = collections.defaultdict(list)
        fail_rows = []
        pass_rows = []
        rounds = v3_rounds(con)
        if rounds:
            for pl, in con.execute(
                "SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') IN (%s)"
                % ",".join("?" * len(rounds)),
                rounds,
            ):
                p = json.loads(pl)
                if p.get("dup_of") or p.get("arm") == "dup":
                    continue
                v = where(os.path.join(p["folder"], p["name"] + ".png"))
                if not v:
                    continue
                T = [t.replace("_", " ").strip() for t in tags_of(p["text"]) if t.strip()]
                cast = p.get("cast", "pair" if "1boy" in T else "solo")
                if v == "keep":
                    if tuple(T) not in seen_keep:
                        if near and near(cast, frozenset(T)) >= NEAR:
                            n_near[p["round"]] += 1
                        else:
                            seen_keep.add(tuple(T))
                            keep.append((cast, T, p["round"]))
                elif v == "trash":
                    fail_rows.append((cast, T, None, f"v3_trash:{p['round']}"))
                elif v == "pass":
                    pass_rows.append((cast, T, p["round"]))
                if "slot" in p:
                    by_slot[(p["round"], p["slot"], cast)].append((v, T))

        for (_, _, cast), items in by_slot.items():
            keeps = [set(T) for v, T in items if v == "keep"]
            if not keeps:
                continue
            union_keep = set().union(*keeps)
            for v, T in items:
                if v in ("trash", "pass"):
                    culprits = [t for t in T if t not in union_keep and t not in CAST_TAGS]
                    if len(culprits) >= 2:
                        fail_rows.append((cast, T, culprits, f"slot_{v}"))

        # Add checked sorted folders
        for r in folder_records:
            cast, T, v, lbl = r["cast"], r["all"], r["verdict"], r["round"]
            if v == "keep":
                if tuple(T) not in seen_keep:
                    seen_keep.add(tuple(T))
                    keep.append((cast, T, lbl))
            elif v == "trash":
                fail_rows.append((cast, T, None, lbl))
            elif v == "pass":
                pass_rows.append((cast, T, lbl))

        return ts, keep, fail_rows, pass_rows, n_near
    finally:
        if close_con:
            con.close()


def build(data, with_near, splits, on_disk=True, con=None, folder_records=(), prompt_map=None, scan_roots=None):
    """Build updated corpus lines for selected `splits` (ts, keep, fail), keeping Danbooru base lines intact."""
    from treegen import Facets
    fac = Facets(data["vocab"][len(SPECIAL) + len(GIVEN):])
    refine_facets(fac)
    ts, keep, fail_rows, pass_rows, n_near = gather(
        with_near=with_near,
        on_disk=on_disk,
        con=con,
        folder_records=folder_records,
        prompt_map=prompt_map,
        scan_roots=scan_roots,
    )

    redo = set(splits) | ({"keep_hold_r78"} if "keep" in splits else set())
    if "fail" in splits:
        lines = [
            L for L in data["corpus"]
            if L["split"] not in redo or (L["split"] == "fail" and str(L.get("origin", "")).startswith("w1_"))
        ]
    else:
        lines = [L for L in data["corpus"] if L["split"] not in redo]

    lost = collections.Counter()
    seen_new_fail = {(L["cast"], tuple(L["tags"])) for L in lines if L["split"] == "fail"}

    for split, src in (("ts", ts), ("keep", keep)):
        if split not in splits:
            continue
        for cast, T, origin in src:
            L = suite_line(fac, cast, T, split, origin=origin)
            if L:
                lines.append(L)
            else:
                lost[split] += 1

    if "fail" in splits:
        for cast, T, culprits, origin in fail_rows:
            L = suite_line(fac, cast, T, "fail", origin=origin, culprits=culprits)
            if L:
                sig = (cast, tuple(L["tags"]))
                if sig not in seen_new_fail or L.get("culprits"):
                    seen_new_fail.add(sig)
                    lines.append(L)
            else:
                lost["fail"] += 1

    # Build DPO Keep > Pass pairs matched within same (cast, rating)
    pass_lines_by_bucket = collections.defaultdict(list)
    for cast, T, origin in pass_rows:
        L = suite_line(fac, cast, T, "pass", origin=origin)
        if L:
            pass_lines_by_bucket[(L["cast"], L["rating"])].append(L)

    keep_lines_by_bucket = collections.defaultdict(list)
    for L in lines:
        if L["split"] == "keep":
            keep_lines_by_bucket[(L["cast"], L["rating"])].append(L)

    rng_dpo = random.Random(20261129)
    dpo_pairs = []
    for key, klist in sorted(keep_lines_by_bucket.items()):
        plist = pass_lines_by_bucket.get(key)
        if not plist:
            continue
        kcopy = list(klist)
        pcopy = list(plist)
        rng_dpo.shuffle(kcopy)
        rng_dpo.shuffle(pcopy)
        cap = min(2000, max(len(kcopy), len(pcopy)))
        for idx in range(cap):
            kw = kcopy[idx % len(kcopy)]
            pl = pcopy[idx % len(pcopy)]
            if tuple(kw["tags"]) != tuple(pl["tags"]):
                dpo_pairs.append((kw, pl))
    if len(dpo_pairs) > 4000:
        rng_dpo.shuffle(dpo_pairs)
        dpo_pairs = dpo_pairs[:4000]

    return lines, lost, n_near, dpo_pairs


def report(old, new, lost, n_near, dpo_pairs=()):
    def count(corpus):
        return collections.Counter(L["split"] for L in corpus)
    o, n = count(old), count(new)
    summary = {"splits": {}, "new_lines": {}, "lost": dict(lost), "dpo_pairs": len(dpo_pairs)}
    print(f"{'split':14s} {'in use':>7s} {'now':>7s}")
    for sp in sorted(set(o) | set(n)):
        print(f"{sp:14s} {o[sp]:7d} {n[sp]:7d}")
        summary["splits"][sp] = {"in_use": o[sp], "now": n[sp]}
    had = {(L["split"], tuple(L["tags"])) for L in old}
    for sp in ("ts", "keep", "fail"):
        new_lines = sum((sp, tuple(L["tags"])) not in had for L in new if L["split"] == sp)
        summary["new_lines"][sp] = new_lines
        print(f"  {sp}: {new_lines} lines not in the suite in use; {lost[sp]} left out (fewer than 4 known tags)")
    print(f"  dpo Keep>Pass pairs: {len(dpo_pairs)}")
    if n_near:
        print(f"  kept near-copies left out: {sum(n_near.values())}", dict(n_near.most_common()))
    return summary


def signature(corpus):
    return hashlib.sha1(json.dumps([(L["split"], L["tags"]) for L in corpus], ensure_ascii=False).encode()).hexdigest()


def list_snapshots(suite_dir=None):
    suite_dir = _active_user_suite_dir(suite_dir)
    snaps = []
    if not os.path.isdir(suite_dir):
        return snaps
    with os.scandir(suite_dir) as it:
        for e in it:
            if not (e.is_dir() and e.name.startswith("prev_")):
                continue
            b = os.path.join(e.path, "best.pt")
            c = os.path.join(e.path, "corpus.json")
            if os.path.exists(b) and os.path.exists(c):
                snaps.append({
                    "name": e.name,
                    "created_at": os.path.getmtime(e.path),
                    "has_critic": os.path.exists(os.path.join(e.path, "failure_ml.pt")),
                    "has_reranker": os.path.exists(os.path.join(e.path, "qwen_reranker.pt")),
                })
    snaps.sort(key=lambda s: s["created_at"], reverse=True)
    return snaps


def _simulate_eval(suite_dir, critic_path, device="cpu", sim_n=100, seed=20261129, reranker_path=None):
    """Run deterministic `sim_n` prompt draws and measure diversity, near-copy rate, and optional mean predicted trash."""
    import torch
    from v3.lora_produce import MultiLoRAArmProducer, is_base_suite, load_policy
    from v3.r10_round import CAST_TAGS

    pol = load_policy(suite_dir)
    ex = pol["exploit"]
    base_mode = is_base_suite(suite_dir)
    eff_critic = None if base_mode else (critic_path if (critic_path and os.path.exists(critic_path)) else None)
    eff_reranker = None if base_mode else (reranker_path if (reranker_path and os.path.exists(reranker_path)) else None)
    use_q = "on" if (eff_reranker and device == "cuda") else "off"
    w_ml = float(ex.get("w_ml_step", 0.0)) if eff_critic is not None else 0.0

    prod = MultiLoRAArmProducer(
        random.Random(seed),
        w_ts=ex.get("w_ts", 0.0),
        w_keep=ex.get("w_keep", 0.0),
        w_fail=ex.get("w_fail", 0.0),
        w_ml_step=w_ml,
        use_ml_selector=True,
        novel_bonus=ex.get("novel_bonus", 0.0),
        device=device,
        suite_dir=suite_dir,
        critic_path=eff_critic,
        policy=pol,
        reranker_path=eff_reranker,
        use_qwen_reranker=use_q,
    )
    rng = random.Random(seed)
    all_tags = []
    distinct = set()
    near_copies = 0
    pred_trash = []
    available_casts = [c for c in ("solo", "pair") if prod.by_cast.get(c)]
    if not available_casts:
        available_casts = ["solo"]
    try:
        for k in range(sim_n):
            if len(available_casts) == 2:
                cast = "solo" if k < sim_n // 2 else "pair"
            else:
                cast = available_casts[0]
            prod.rng = random.Random(rng.getrandbits(64))
            T = prod.one(cast, n_cand=4, explore=0.15, anti_near=True)
            sc_tags = [t for t in T if t not in CAST_TAGS]
            all_tags.extend(sc_tags)
            distinct.update(sc_tags)
            if prod.near(cast, frozenset(sc_tags)) >= NEAR:
                near_copies += 1
            if prod.critic is not None:
                pred_trash.append(prod.critic.score(T)["trash"])
    finally:
        prod.close()
        del prod
        if torch.cuda.is_available():
            torch.cuda.empty_cache()
    return {
        "unique_tag_ratio": round(len(distinct) / max(len(all_tags), 1), 4),
        "near_copy_rate": round(near_copies / max(sim_n, 1), 4),
        "mean_pred_trash": round(sum(pred_trash) / len(pred_trash), 4) if pred_trash else None,
    }


def verify_staged(current_dir, staged_dir, current_critic_path, staged_critic_path, train_metrics,
                  device="cpu", sim_n=100, seed=20261129, current_reranker_path=None, staged_reranker_path=None,
                  starting_from_base=False):
    """Offline safety gate comparing currently active suite vs staged suite."""
    base_sim = _simulate_eval(
        current_dir, current_critic_path, device=device, sim_n=sim_n, seed=seed, reranker_path=current_reranker_path
    )
    new_sim = _simulate_eval(
        staged_dir, staged_critic_path, device=device, sim_n=sim_n, seed=seed, reranker_path=staged_reranker_path
    )

    reasons = []
    # Check finite losses & held-out user NLL across trained splits
    for sp_key in ("keep_nll", "ts_nll", "fail_nll"):
        sp_m = train_metrics.get(sp_key) or {}
        if not sp_m:
            continue
        new_v = sp_m.get("new")
        old_v = sp_m.get("old")
        if new_v is not None and not math.isfinite(float(new_v)):
            reasons.append(f"{sp_key} non-finite ({new_v})")
            continue
        if old_v is not None and new_v is not None:
            tol = 0.0 if starting_from_base else 0.05
            if sp_key == "keep_nll" or starting_from_base:
                if float(new_v) > float(old_v) + tol:
                    reasons.append(f"{sp_key} degraded ({old_v:.3f} -> {new_v:.3f})")

    dpo = train_metrics.get("dpo") or {}
    if not dpo.get("skipped") and dpo.get("pref_acc") is not None:
        if dpo.get("val_nll") is not None and not math.isfinite(float(dpo["val_nll"])):
            reasons.append("dpo_val_nll non-finite")
        if dpo["pref_acc"] < 0.52:
            reasons.append(f"dpo_pref_acc below threshold ({dpo['pref_acc']:.3f} < 0.52)")

    cm = train_metrics.get("critic") or {}
    if not cm.get("skipped"):
        if cm.get("old_trash_auc") is not None and cm.get("new_trash_auc") is not None:
            if cm["new_trash_auc"] < cm["old_trash_auc"] - 0.015:
                reasons.append(f"critic_trash_auc dropped ({cm['old_trash_auc']:.3f} -> {cm['new_trash_auc']:.3f})")
        if cm.get("old_keep_auc") is not None and cm.get("new_keep_auc") is not None:
            if cm["new_keep_auc"] < cm["old_keep_auc"] - 0.015:
                reasons.append(f"critic_keep_auc dropped ({cm['old_keep_auc']:.3f} -> {cm['new_keep_auc']:.3f})")

    qm = train_metrics.get("qwen_reranker") or {}
    if qm.get("old_keep_auc") is not None and qm.get("new_keep_auc") is not None:
        if qm["new_keep_auc"] < qm["old_keep_auc"] - 0.015:
            reasons.append(f"qwen_keep_auc dropped ({qm['old_keep_auc']:.3f} -> {qm['new_keep_auc']:.3f})")

    div_floor = 0.70 if starting_from_base else 0.85
    if base_sim["unique_tag_ratio"] > 0 and new_sim["unique_tag_ratio"] < div_floor * base_sim["unique_tag_ratio"]:
        reasons.append(
            f"diversity dropped ({base_sim['unique_tag_ratio']:.3f} -> {new_sim['unique_tag_ratio']:.3f})"
        )
    near_cap = max(0.25 if starting_from_base else 0.15, base_sim["near_copy_rate"] + 0.03)
    if new_sim["near_copy_rate"] > near_cap:
        reasons.append(
            f"near_copy_rate too high ({base_sim['near_copy_rate']:.3f} -> {new_sim['near_copy_rate']:.3f})"
        )
    if (
        base_sim.get("mean_pred_trash") is not None
        and new_sim.get("mean_pred_trash") is not None
        and new_sim["mean_pred_trash"] > base_sim["mean_pred_trash"] + 0.015
    ):
        reasons.append(
            f"mean_pred_trash rose ({base_sim['mean_pred_trash']:.4f} -> {new_sim['mean_pred_trash']:.4f})"
        )

    return len(reasons) == 0, reasons, {"base_sim": base_sim, "staged_sim": new_sim}


def rollback_snapshot(snapshot_name, suite_dir=None, critic_path=None, reranker_path=None, con=None):
    """Restore a `prev_*` snapshot atomically into active production (`suite_dir`, `critic_path`, `reranker_path`)."""
    suite_dir = _active_user_suite_dir(suite_dir)
    default_critic, default_reranker = _default_kb_paths()
    critic_path = critic_path or default_critic
    reranker_path = reranker_path or default_reranker
    if not snapshot_name or os.path.basename(snapshot_name) != snapshot_name or not snapshot_name.startswith("prev_"):
        raise ValueError(f"invalid snapshot name: {snapshot_name}")
    snap_dir = os.path.join(suite_dir, snapshot_name)
    if not (os.path.isdir(snap_dir) and os.path.exists(os.path.join(snap_dir, "best.pt"))
            and os.path.exists(os.path.join(snap_dir, "corpus.json"))):
        raise FileNotFoundError(f"snapshot incomplete or not found: {snap_dir}")

    has_active_suite = (
        os.path.isfile(os.path.join(suite_dir, "best.pt"))
        and os.path.isfile(os.path.join(suite_dir, "corpus.json"))
    )
    if has_active_suite:
        backup_name, backup_dir = _make_unique_subdir(suite_dir, "prev_before_rollback")
        for fname in SUITE_MANAGED:
            src = os.path.join(suite_dir, fname)
            if os.path.exists(src):
                shutil.copy2(src, backup_dir)
        if os.path.exists(critic_path):
            shutil.copy2(critic_path, os.path.join(backup_dir, "failure_ml.pt"))
        if os.path.exists(reranker_path):
            shutil.copy2(reranker_path, os.path.join(backup_dir, "qwen_reranker.pt"))
    else:
        backup_name, backup_dir = "", None

    managed_targets = [
        (
            os.path.join(snap_dir, f),
            os.path.join(suite_dir, f),
            os.path.join(backup_dir, f) if backup_dir else None,
        )
        for f in SUITE_MANAGED
    ]
    managed_targets.extend([
        (
            os.path.join(snap_dir, "failure_ml.pt"),
            critic_path,
            os.path.join(backup_dir, "failure_ml.pt") if backup_dir else None,
        ),
        (
            os.path.join(snap_dir, "qwen_reranker.pt"),
            reranker_path,
            os.path.join(backup_dir, "qwen_reranker.pt") if backup_dir else None,
        ),
    ])

    tmp_files = []
    try:
        for snap_src, dst_path, _ in managed_targets:
            if os.path.exists(snap_src):
                os.makedirs(os.path.dirname(os.path.abspath(dst_path)), exist_ok=True)
                tmp_path = dst_path + ".tmp"
                tmp_files.append(tmp_path)
                shutil.copy2(snap_src, tmp_path)
                os.replace(tmp_path, dst_path)
            elif os.path.exists(dst_path):
                os.remove(dst_path)
    except Exception:
        for _, dst_path, bkp_src in managed_targets:
            try:
                if bkp_src and os.path.exists(bkp_src):
                    os.makedirs(os.path.dirname(os.path.abspath(dst_path)), exist_ok=True)
                    tmp_path = dst_path + ".tmp"
                    tmp_files.append(tmp_path)
                    shutil.copy2(bkp_src, tmp_path)
                    os.replace(tmp_path, dst_path)
                elif os.path.exists(dst_path):
                    os.remove(dst_path)
            except Exception as exc:
                print(f"! rollback restore error for {dst_path}: {exc}", file=sys.stderr, flush=True)
        raise
    finally:
        for tp in tmp_files:
            if os.path.exists(tp):
                try:
                    os.remove(tp)
                except OSError:
                    pass

    if con is not None:
        rid = sha1("rollback", snapshot_name, time.time())
        snap_opt = backup_name or None
        with batch(con):
            con.execute(
                "INSERT INTO retrain_history(id, created_at, status, metrics_json, snapshot_dir) VALUES (?, ?, ?, ?, ?)",
                (rid, time.time(), "rollback", json.dumps({"restored": snapshot_name, "backup": snap_opt}), snap_opt),
            )
    return {"status": "rolled_back", "restored": snapshot_name, "backup": backup_name}


def reset_to_base(
    suite_dir=None,
    critic_path=None,
    reranker_path=None,
    base_suite_dir=None,
    data_dir=None,
    con=None,
):
    """Archive the active personalized suite + user `kb` checkpoints into `prev_before_reset_*`,
    remove active user overrides so suite resolution reverts immediately to read-only `base_suite`,
    and record `reset_to_base` in `retrain_history`."""
    eff_data_dir = data_dir or _active_data_dir()
    suite_dir = _active_user_suite_dir(suite_dir)
    default_critic, default_reranker = _default_kb_paths()
    critic_path = critic_path or default_critic
    reranker_path = reranker_path or default_reranker

    if not (
        os.path.isfile(os.path.join(suite_dir, "best.pt"))
        and os.path.isfile(os.path.join(suite_dir, "corpus.json"))
    ):
        raise ValueError("Already using Danbooru Base Model (no personalized user suite active)")

    resolved_base = resolve_base_suite_dir(explicit_base_dir=base_suite_dir)
    if not (
        resolved_base
        and os.path.isfile(os.path.join(resolved_base, "best.pt"))
        and os.path.isfile(os.path.join(resolved_base, "corpus.json"))
    ):
        raise ValueError("Cannot reset to base: Danbooru Base Suite (best.pt + corpus.json) is not available")

    base_name = f"prev_before_reset_{datetime.datetime.now():%Y%m%d_%H%M%S_%f}"
    snap_name = base_name
    snap_dir = os.path.join(suite_dir, snap_name)
    suffix = 1
    while os.path.exists(snap_dir):
        snap_name = f"{base_name}_{suffix}"
        snap_dir = os.path.join(suite_dir, snap_name)
        suffix += 1

    staging_dir = os.path.join(suite_dir, f".tmp_{snap_name}_{os.getpid()}")
    if os.path.exists(staging_dir):
        shutil.rmtree(staging_dir, ignore_errors=True)
    os.makedirs(staging_dir, exist_ok=True)

    managed_sources = [(fname, os.path.join(suite_dir, fname)) for fname in SUITE_MANAGED]
    managed_sources.extend([
        ("failure_ml.pt", critic_path),
        ("qwen_reranker.pt", reranker_path),
    ])

    try:
        for fname, src_path in managed_sources:
            if os.path.isfile(src_path):
                shutil.copy2(src_path, os.path.join(staging_dir, fname))
        os.replace(staging_dir, snap_dir)
    except Exception:
        shutil.rmtree(staging_dir, ignore_errors=True)
        raise

    removed_files = []
    try:
        for fname, active_path in managed_sources:
            if os.path.isfile(active_path):
                os.remove(active_path)
                removed_files.append(fname)
        state_path = os.path.join(eff_data_dir, "lora_produce_state.json")
        if os.path.isfile(state_path):
            os.remove(state_path)
            removed_files.append("lora_produce_state.json")
    except Exception:
        for fname, active_path in managed_sources:
            bkp_src = os.path.join(snap_dir, fname)
            if os.path.isfile(bkp_src) and not os.path.exists(active_path):
                try:
                    os.makedirs(os.path.dirname(os.path.abspath(active_path)), exist_ok=True)
                    shutil.copy2(bkp_src, active_path)
                except Exception as exc:
                    print(f"! reset_to_base restore error for {active_path}: {exc}", file=sys.stderr, flush=True)
        raise

    close_con = con is None
    db_con = con if con is not None else connect(_active_v3_db_path())
    try:
        now = time.time()
        rid = sha1("reset_to_base", snap_name, f"{now:.6f}")
        metrics = json.dumps({"backup": snap_name, "restored": "base_suite"})
        with batch(db_con):
            db_con.execute(
                "INSERT INTO retrain_history(id, created_at, status, metrics_json, snapshot_dir) VALUES (?, ?, ?, ?, ?)",
                (rid, now, "reset_to_base", metrics, snap_name),
            )
    finally:
        if close_con:
            db_con.close()

    return {
        "status": "reset_to_base",
        "snapshot": snap_name,
        "removed_files": removed_files,
    }


def _read_active_meta(suite_dir):
    meta_path = os.path.join(suite_dir, "active_meta.json")
    if os.path.isfile(meta_path):
        try:
            with open(meta_path, encoding="utf-8") as fh:
                data = json.load(fh)
            if isinstance(data, dict):
                return data
        except Exception:
            pass
    best_path = os.path.join(suite_dir, "best.pt")
    if os.path.isfile(best_path):
        return {"at": datetime.datetime.fromtimestamp(os.path.getmtime(best_path)).strftime("%Y-%m-%d %H:%M")}
    return {}


def folders_data(con=None, scan_roots=None):
    from v3.lora_produce import load_policy
    close_con = con is None
    con = con or connect(_active_v3_db_path())
    try:
        user_suite = _active_user_suite_dir()
        active_suite, _ = resolve_active_suite_dir(user_suite_dir=user_suite)
        folders = discover_folders(con, scan_roots=scan_roots)
        snaps = list_snapshots(user_suite)
        policy = load_policy(active_suite)
        active_meta = _read_active_meta(active_suite)
        history = []
        for rid, ts, status, mj, sdir in con.execute(
            "SELECT id, created_at, status, metrics_json, snapshot_dir FROM retrain_history ORDER BY created_at DESC LIMIT 8"
        ):
            try:
                m = json.loads(mj)
            except Exception as exc:
                print(f"! folders_data bad history json ({rid}): {exc}", file=sys.stderr, flush=True)
                m = {}
            history.append({"id": rid, "created_at": ts, "status": status, "metrics": m, "snapshot_dir": sdir})
        return {
            "active_model": active_meta,
            "snapshots": snaps,
            "policy": policy,
            "folders": folders,
            "history": history,
        }
    finally:
        if close_con:
            con.close()


def folders_cmd(args):
    use_json = getattr(args, "json", False)
    with isolate_stdout_for_json(use_json) as proto_out:
        payload = folders_data()
        if use_json:
            proto_out.write(json.dumps(payload, ensure_ascii=False) + "\n")
            proto_out.flush()
        else:
            print(f"Active suite: {payload['active_model']}")
            print(f"Folders ({len(payload['folders'])}):")
            for f in payload["folders"][:20]:
                mark = "[x]" if f["done"] else "[ ]"
                print(f"  {mark} {f['label']:24s}  keep={f['n_keep']:4d}  trash={f['n_trash']:4d}  root={f['n_root']:5d}")
            print(f"Snapshots: {[s['name'] for s in payload['snapshots']]}")


def mark_folder(folder, done, con=None, scan_roots=None):
    target = norm_path(folder)
    if not os.path.isdir(target):
        raise FileNotFoundError(f"folder does not exist: {target}")
    close_con = con is None
    con = con or connect(_active_v3_db_path())
    try:
        folders = discover_folders(con, scan_roots=scan_roots)
        match = next((f for f in folders if f["path"].lower() == target.lower()), None)
        canonical = match["path"] if match else target
        n_keep = match["n_keep"] if match else _count_images(os.path.join(target, "_Keep"))[0]
        n_trash = match["n_trash"] if match else _count_images(os.path.join(target, "_Trash"))[0]
        n_root = match["n_root"] if match else _count_images(target)[0]
        with batch(con):
            if done:
                con.execute(
                    "INSERT INTO sorted_folder(path, marked_at, n_keep, n_pass, n_trash) VALUES (?, ?, ?, ?, ?) "
                    "ON CONFLICT(path) DO UPDATE SET marked_at=excluded.marked_at, n_keep=excluded.n_keep, "
                    "n_pass=excluded.n_pass, n_trash=excluded.n_trash",
                    (canonical, time.time(), n_keep, n_root, n_trash),
                )
            else:
                con.execute("DELETE FROM sorted_folder WHERE lower(path) = lower(?)", (canonical,))
        return {"path": canonical, "done": bool(done), "n_keep": n_keep, "n_trash": n_trash, "n_root": n_root}
    finally:
        if close_con:
            con.close()


def mark_cmd(args):
    use_json = getattr(args, "json", False)
    with isolate_stdout_for_json(use_json) as proto_out:
        try:
            res = mark_folder(args.folder, bool(args.done))
        except FileNotFoundError as exc:
            sys.exit(str(exc))
        if use_json:
            proto_out.write(json.dumps(res, ensure_ascii=False) + "\n")
            proto_out.flush()
        else:
            print(f"{res['path']}: done={res['done']} (keep={res['n_keep']}, trash={res['n_trash']}, root={res['n_root']})")


def scan_data(no_near_copies=False, con=None, scan_roots=None, comfy_db=None, extra_prompts=None):
    close_con = con is None
    con = con or connect(_active_v3_db_path())
    try:
        user_suite = _active_user_suite_dir()
        source_suite, _ = resolve_active_suite_dir(user_suite_dir=user_suite)
        with open(os.path.join(source_suite, "corpus.json"), encoding="utf-8") as f:
            data = json.load(f)
        folders = discover_folders(con, scan_roots=scan_roots)
        pmap = read_comfyview_prompts(comfy_db=comfy_db, extra_prompts=extra_prompts)
        folder_records = _scan_folder_verdicts(con, folders, pmap)
        lines, lost, n_near, dpo_pairs = build(
            data,
            not no_near_copies,
            list(TASKS),
            con=con,
            folder_records=folder_records,
            prompt_map=pmap,
            scan_roots=scan_roots,
        )
        pol = compute_ledger_policy(con, source_suite, folder_records, set(data["vocab"]))
        summary = report(data["corpus"], lines, lost, n_near, dpo_pairs=dpo_pairs)
        summary["checked_folders"] = sum(1 for f in folders if f["done"])
        summary["folder_records"] = len(folder_records)
        summary["policy"] = pol
        return summary
    finally:
        if close_con:
            con.close()


def scan(args):
    use_json = getattr(args, "json", False)
    with isolate_stdout_for_json(use_json) as proto_out:
        summary = scan_data(no_near_copies=bool(args.no_near_copies))
        if use_json:
            proto_out.write(json.dumps(summary, ensure_ascii=False) + "\n")
            proto_out.flush()


def _has_legacy_critic_rows(con):
    """Return True only when legacy author `week1` or `r1..r8` renders exist in `v3.sqlite`."""
    if con is None:
        return False
    try:
        if con.execute("SELECT 1 FROM render WHERE source = 'week1' LIMIT 1").fetchone() is not None:
            return True
        return (
            con.execute(
                "SELECT 1 FROM job WHERE kind = 'render' "
                "AND json_extract(payload, '$.round') IN ('r1','r2','r3','r4','r5','r6','r7','r8') "
                "LIMIT 1"
            ).fetchone()
            is not None
        )
    except sqlite3.Error:
        return False


def _zero_lora_adapter(adapter):
    import torch
    with torch.no_grad():
        for p in adapter.parameters():
            p.zero_()


def train_run(device="auto", no_near_copies=False, fresh=False, only=None, skip_dpo=False,
              force=False, json_progress=False, progress_cb=None, con=None,
              scan_roots=None, comfy_db=None, extra_prompts=None,
              suite_dir=None, sim_n=100,
              min_split_rows=MIN_SPLIT_ROWS, min_dpo_pairs=MIN_DPO_PAIRS,
              min_critic_keep=MIN_CRITIC_KEEP, min_critic_trash=MIN_CRITIC_TRASH,
              min_critic_total=MIN_CRITIC_TOTAL):
    import torch
    from v3.failure_ml import fit_critic_staged
    from v3.lora_produce import is_base_suite
    from v3.qwen_reranker import QWEN_TOKENIZER, QWEN_WEIGHTS, fit_qwen_reranker_staged

    user_suite_dir = _active_user_suite_dir(suite_dir)
    source_suite_dir, is_bundled_base = resolve_active_suite_dir(user_suite_dir=user_suite_dir)
    starting_from_base = bool(is_bundled_base or is_base_suite(source_suite_dir))
    next_dir = _active_next_dir(user_suite_dir)
    CRITIC_PATH, RERANKER_PATH = _default_kb_paths()

    jp = bool(json_progress)
    dev, comfy_st, cuda_fallback_reason = _resolve_device_with_fallback(device)
    device_label = CUDA_FALLBACK_DEVICE_LABEL if cuda_fallback_reason else dev
    close_con = con is None
    con = con or connect(_active_v3_db_path())
    try:
        if cuda_fallback_reason:
            emit_progress(0, f"DEVICE {device_label}", jp, progress_cb)
        emit_progress(5, f"Scanning folders & building corpus (device={device_label})", jp, progress_cb)

        source_corpus = os.path.join(source_suite_dir, "corpus.json")
        source_best = os.path.join(source_suite_dir, "best.pt")
        if not (os.path.isfile(source_corpus) and os.path.isfile(source_best)):
            raise FileNotFoundError(f"Active Multi-LoRA suite missing best.pt/corpus.json in {source_suite_dir}")

        os.makedirs(next_dir, exist_ok=True)
        with open(source_corpus, encoding="utf-8") as f:
            data = json.load(f)
        names = [only] if only else list(TASKS)

        folders = discover_folders(con, scan_roots=scan_roots)
        pmap = read_comfyview_prompts(comfy_db=comfy_db, extra_prompts=extra_prompts)
        folder_records = _scan_folder_verdicts(con, folders, pmap)

        staged = os.path.join(next_dir, "corpus.json")
        if os.path.exists(staged) and not fresh:
            with open(staged, encoding="utf-8") as f:
                nxt = json.load(f)
        else:
            nxt = None

        lines, lost, n_near, dpo_pairs = build(
            data,
            not no_near_copies,
            names,
            con=con,
            folder_records=folder_records,
            prompt_map=pmap,
            scan_roots=scan_roots,
        )
        new_sig = signature(lines)
        if (
            nxt
            and nxt.get("splits") == names
            and nxt.get("near_copies") == (not no_near_copies)
            and nxt.get("dpo_pairs") is not None
            and nxt.get("sig") == new_sig
        ):
            print(f"going on with the corpus in {next_dir} (built {nxt['built']})", flush=True)
            dpo_pairs = nxt["dpo_pairs"]
        else:
            report(data["corpus"], lines, lost, n_near, dpo_pairs=dpo_pairs)
            nxt = dict(
                data,
                corpus=lines,
                split_counts=dict(collections.Counter(L["split"] for L in lines)),
                built=f"{datetime.datetime.now():%Y-%m-%d %H:%M}",
                sig=new_sig,
                splits=names,
                near_copies=not no_near_copies,
                dpo_pairs=dpo_pairs,
            )
            for f in glob.glob(os.path.join(next_dir, "stage_lora_*.pt")) + glob.glob(os.path.join(next_dir, "lora_*.pt")):
                try:
                    os.remove(f)
                except FileNotFoundError:
                    pass
            tmp = staged + ".tmp"
            with open(tmp, "w", encoding="utf-8") as f:
                json.dump(nxt, f, ensure_ascii=False)
            os.replace(tmp, staged)

        corpus = nxt["corpus"]
        ix = {t: i for i, t in enumerate(nxt["vocab"])}
        pad = ix["<pad>"]

        # Partition each requested split with >= 1 held-out validation floor & minimum row viability
        by = collections.defaultdict(list)
        for i, L in enumerate(corpus):
            by[L["split"]].append(i)

        split = {}
        trainable_names = []
        skipped_splits = {}
        for name in names:
            idx = by[name][:]
            if len(idx) < min_split_rows:
                skipped_splits[name] = {
                    "skipped": True,
                    "reason": f"only {len(idx)} rows (< {min_split_rows})",
                    "n_rows": len(idx),
                }
                continue
            random.Random(f"val-{name}").shuffle(idx)
            va_count = max(1, min(len(idx) - 1, max(1, int(round(0.10 * len(idx))))))
            split[name] = (idx[va_count:], idx[:va_count])
            trainable_names.append(name)

        if not trainable_names:
            raise ValueError(
                f"No curated training samples ready (need at least {min_split_rows} valid tagged images "
                "in _Keep, _Trash, or tag screening across checked folders). Check at least one curated "
                "folder in Self-Improve and try again."
            )

        # Load frozen Danbooru Base + existing LoRA weights preserving `model_cfg`
        src_ckpt = torch.load(source_best, map_location=dev, weights_only=False)
        model_cfg = src_ckpt.get("model_cfg") if isinstance(src_ckpt, dict) else None
        net_kwargs = {}
        if isinstance(model_cfg, dict):
            for k in ("dim", "layers", "heads", "r"):
                if k in model_cfg and model_cfg[k] is not None:
                    net_kwargs[k] = int(model_cfg[k])
        net = MultiLoRAGPT(len(nxt["vocab"]), nxt["comp_meta"], **net_kwargs).to(dev)
        net.load_state_dict(src_ckpt["model"])
        lora_r = int((model_cfg or {}).get("r") or net.loras["keep"].r)

        # Zero out skipped splits so empty splits never carry stale/untrained bias
        for sp_skipped in skipped_splits:
            _zero_lora_adapter(net.loras[sp_skipped])

        had = {(L["split"], tuple(L["tags"])) for L in data["corpus"]}

        def val_of(items):
            if not items:
                return None
            with torch.no_grad():
                return sum(float(loss_of(net, x, no, pad)) * len(x) for x, no in make_batches(items, pad, dev, 128)) / len(items)

        checked_count = con.execute("SELECT count(*) FROM sorted_folder").fetchone()[0]
        metrics = {
            "device": device_label,
            "comfy": comfy_st,
            "checked_folders": checked_count,
            "starting_from_base": starting_from_base,
            "trained_loras": list(trainable_names),
            "skipped_splits": skipped_splits,
        }
        pct_map = {"ts": 15, "keep": 35, "fail": 65}

        for name in trainable_names:
            emit_progress(pct_map[name], f"Training LoRA_{name}", jp, progress_cb)
            tr, va = split[name]
            out = os.path.join(next_dir, f"stage_lora_{name}.pt")
            w_cfg, max_ep, lr, is_fail = TASKS[name]
            va_enc = [encode(corpus[i], ix, random.Random(i), 0.0, "r8") for i in va]
            fresh_enc = [encode(corpus[i], ix, random.Random(i), 0.0, "r8") for i in va
                         if (name, tuple(corpus[i]["tags"])) not in had]
            eval_enc = fresh_enc if fresh_enc else va_enc

            if starting_from_base:
                net.set_lora_weights(ts=0.0, keep=0.0, fail=0.0)
            else:
                net.set_lora_weights(**w_cfg)
            net.eval()
            old_val = val_of(eval_enc) if eval_enc else None

            if os.path.exists(out):
                st = torch.load(out, map_location=dev, weights_only=False)
                if st.get("sig") == nxt["sig"]:
                    net.loras[name].load_state_dict(st["lora"])
                    metrics[f"{name}_nll"] = {"old": st.get("old_val"), "new": st.get("new_val", st.get("val"))}
                    continue

            print(f"\n=== LoRA_{name}: {len(tr)} train, {len(va)} val ({len(fresh_enc)} new since suite in use) ===", flush=True)
            torch.manual_seed(901)
            net.loras[name] = LoRAAdapter(len(nxt["vocab"]), net.dim, net.n_layers, r=lora_r).to(dev)
            sd, val = train_lora(net, name, corpus, tr, va, ix, pad, dev, random.Random(f"train-{name}"), w_cfg, is_fail,
                                 max_ep, lr)
            if sd is None or val is None or not math.isfinite(float(val)):
                raise RuntimeError(f"LoRA_{name} training produced non-finite validation loss: {val}")
            net.loras[name].load_state_dict(sd)
            net.set_lora_weights(**w_cfg)
            net.eval()
            new_eval = val_of(eval_enc) if eval_enc else val
            metrics[f"{name}_nll"] = {
                "old": round(old_val, 4) if old_val is not None else None,
                "new": round(new_eval, 4) if new_eval is not None else None,
            }
            note = f"val {val:.3f}"
            if eval_enc and old_val is not None and new_eval is not None:
                note += f"; held-out {old_val:.3f} -> {new_eval:.3f}"
            save_atomic({"lora": sd, "val": val, "old_val": old_val, "new_val": new_eval, "note": note, "sig": nxt["sig"]}, out)
            print(f"LoRA_{name}: {note}", flush=True)

        # DPO refinement on Keep > Pass pairs
        if "keep" in trainable_names and not skip_dpo:
            emit_progress(50, f"Refining LoRA_keep with Keep > Pass DPO ({len(dpo_pairs)} pairs)", jp, progress_cb)
            dpo_sd, dpo_m = train_lora_dpo(
                net, dpo_pairs, ix, pad, dev, random.Random("dpo-keep"), min_pairs=min_dpo_pairs
            )
            net.loras["keep"].load_state_dict(dpo_sd)
            metrics["dpo"] = dpo_m
        else:
            reason = "skip_dpo requested" if skip_dpo else "keep adapter skipped"
            metrics["dpo"] = {"skipped": True, "reason": reason, "n_pairs": len(dpo_pairs)}

        # Save staged model weights & corpus before freeing LM from GPU
        keep_keys = {k: v for k, v in nxt.items()
                     if k not in ("built", "requests", "sig", "splits", "near_copies", "dpo_pairs")}
        corpus_tmp = os.path.join(next_dir, "corpus_prod.json.tmp")
        with open(corpus_tmp, "w", encoding="utf-8") as f:
            json.dump(keep_keys, f, ensure_ascii=False)
        os.replace(corpus_tmp, os.path.join(next_dir, "corpus_prod.json"))
        # Mirror staged production corpus to `next_dir/corpus.json`? Keep `corpus_prod.json` separate
        # while ensuring `_simulate_eval` reads `corpus.json` (which already contains `vocab`, `comp_meta`, `corpus`).

        retrained_at = f"{datetime.datetime.now():%Y-%m-%d %H:%M}"
        active_meta = {
            "mode": "personalized",
            "schema_version": 1,
            "at": retrained_at,
            "loras": list(trainable_names),
            "corpus": nxt["built"],
        }
        meta_tmp = os.path.join(next_dir, "active_meta.json.tmp")
        with open(meta_tmp, "w", encoding="utf-8") as f:
            json.dump(active_meta, f, ensure_ascii=False, indent=2)
        os.replace(meta_tmp, os.path.join(next_dir, "active_meta.json"))

        st = torch.load(source_best, map_location="cpu", weights_only=False)
        st["model"] = {k: v.cpu() for k, v in net.state_dict().items()}
        if model_cfg is not None:
            st["model_cfg"] = model_cfg
        st["retrained"] = {"at": retrained_at, "loras": list(trainable_names), "corpus": nxt["built"]}
        save_atomic(st, os.path.join(next_dir, "best.pt"))
        for sp in ("ts", "keep", "fail"):
            torch.save(net.loras[sp].state_dict(), os.path.join(next_dir, f"lora_{sp}.pt"))
        del net
        gc.collect()
        if torch.cuda.is_available():
            torch.cuda.empty_cache()
            torch.cuda.ipc_collect()

        # Thresholded user-only FailurePreferenceCritic retrain
        extra_critic_rows = [
            {
                "round": r["round"],
                "slot": None,
                "file": r["file"],
                "cast": r["cast"],
                "tags": r["tags"],
                "all": r["all"],
                "fail": None,
                "trash": int(r["verdict"] == "trash"),
                "keep": int(r["verdict"] == "keep"),
            }
            for r in folder_records
        ]
        source_meta = _read_active_meta(source_suite_dir)
        source_mode = source_meta.get("mode") if isinstance(source_meta, dict) else None
        user_only_critic = (
            starting_from_base
            or source_mode in ("base", "personalized")
            or not os.path.exists(CRITIC_PATH)
            or not _has_legacy_critic_rows(con)
        )
        n_user_keep = sum(r["keep"] == 1 for r in extra_critic_rows)
        n_user_trash = sum(r["trash"] == 1 for r in extra_critic_rows)
        n_user_total = len(extra_critic_rows)
        critic_below_threshold = user_only_critic and (
            n_user_keep < min_critic_keep
            or n_user_trash < min_critic_trash
            or n_user_total < min_critic_total
        )

        staged_critic = os.path.join(next_dir, "failure_ml.pt")
        if critic_below_threshold:
            staged_critic = None
            metrics["critic"] = {
                "skipped": True,
                "reason": (
                    f"below critic threshold (keep={n_user_keep}/{min_critic_keep}, "
                    f"trash={n_user_trash}/{min_critic_trash}, total={n_user_total}/{min_critic_total})"
                ),
                "n_keep": n_user_keep,
                "n_trash": n_user_trash,
                "n_rows": n_user_total,
            }
        else:
            emit_progress(75, "Training FailurePreferenceCritic", jp, progress_cb)
            critic_metrics = fit_critic_staged(
                staged_critic,
                extra_rows=extra_critic_rows,
                current_model_path=CRITIC_PATH if os.path.exists(CRITIC_PATH) else None,
                device=dev,
                user_only=user_only_critic,
            )
            metrics["critic"] = critic_metrics
            if torch.cuda.is_available():
                torch.cuda.empty_cache()

        # Optional Qwen3 2-Stage Reranker retrain (only on CUDA when local Qwen3 encoder files exist & critic active)
        staged_reranker = os.path.join(next_dir, "qwen_reranker.pt")
        has_qwen_files = os.path.exists(QWEN_WEIGHTS) and os.path.isdir(QWEN_TOKENIZER)
        if dev == "cuda" and has_qwen_files and staged_critic is not None:
            emit_progress(82, "Training Qwen3 2-stage reranker", jp, progress_cb)
            q_metrics = fit_qwen_reranker_staged(
                staged_reranker,
                extra_rows=extra_critic_rows,
                current_path=RERANKER_PATH if os.path.exists(RERANKER_PATH) else None,
                device=dev,
                user_only=user_only_critic,
            )
            metrics["qwen_reranker"] = q_metrics
            print(f"Qwen3 reranker: Keep AUC {q_metrics.get('old_keep_auc')} -> {q_metrics.get('new_keep_auc')} "
                  f"(new_encoded={q_metrics.get('new_encoded')})", flush=True)
        else:
            staged_reranker = None

        # Calibrate policy.json based on trained LoRAs and whether a user critic is active
        critic_active = bool(staged_critic and os.path.exists(staged_critic)) or (
            not starting_from_base and os.path.exists(CRITIC_PATH)
        )
        pol = calibrate_policy(
            con,
            source_suite_dir,
            folder_records,
            set(nxt["vocab"]),
            trainable_names,
            starting_from_base=starting_from_base,
            critic_active=critic_active,
        )
        metrics["policy"] = pol["exploit"]
        pol_tmp = os.path.join(next_dir, "policy.json.tmp")
        with open(pol_tmp, "w", encoding="utf-8") as f:
            json.dump(pol, f, ensure_ascii=False, indent=1)
        os.replace(pol_tmp, os.path.join(next_dir, "policy.json"))

        # Safety Gate: holdout + `sim_n` simulated prompts
        emit_progress(88, f"Running offline safety gate ({sim_n} simulated prompts)", jp, progress_cb)
        net_eval_dev = "cuda" if dev == "cuda" else "cpu"
        current_critic_for_gate = None if starting_from_base else (CRITIC_PATH if os.path.exists(CRITIC_PATH) else None)
        current_reranker_for_gate = None if starting_from_base else (RERANKER_PATH if os.path.exists(RERANKER_PATH) else None)
        passed, reasons, sim_metrics = verify_staged(
            source_suite_dir,
            next_dir,
            current_critic_for_gate,
            staged_critic,
            metrics,
            device=net_eval_dev,
            sim_n=sim_n,
            current_reranker_path=current_reranker_for_gate,
            staged_reranker_path=staged_reranker,
            starting_from_base=starting_from_base,
        )
        metrics["gate"] = sim_metrics

        if passed or force:
            os.makedirs(user_suite_dir, exist_ok=True)
            had_prior_user_suite = (
                os.path.isfile(os.path.join(user_suite_dir, "best.pt"))
                and os.path.isfile(os.path.join(user_suite_dir, "corpus.json"))
            )
            snap_recorded = None
            if had_prior_user_suite:
                snap_name, prev = _make_unique_subdir(user_suite_dir, "prev")
                for f in SUITE_MANAGED:
                    src = os.path.join(user_suite_dir, f)
                    if os.path.exists(src):
                        shutil.copy2(src, prev)
                if os.path.exists(CRITIC_PATH):
                    shutil.copy2(CRITIC_PATH, os.path.join(prev, "failure_ml.pt"))
                if os.path.exists(RERANKER_PATH):
                    shutil.copy2(RERANKER_PATH, os.path.join(prev, "qwen_reranker.pt"))
                snap_recorded = snap_name

            for dst_name, src_name in (
                ("corpus.json", "corpus_prod.json"),
                ("best.pt", "best.pt"),
                ("lora_ts.pt", "lora_ts.pt"),
                ("lora_keep.pt", "lora_keep.pt"),
                ("lora_fail.pt", "lora_fail.pt"),
                ("policy.json", "policy.json"),
                ("active_meta.json", "active_meta.json"),
            ):
                src = os.path.join(next_dir, src_name)
                if os.path.exists(src):
                    tmp = os.path.join(user_suite_dir, dst_name + ".tmp")
                    shutil.copy2(src, tmp)
                    os.replace(tmp, os.path.join(user_suite_dir, dst_name))

            if staged_critic and os.path.exists(staged_critic):
                os.makedirs(os.path.dirname(os.path.abspath(CRITIC_PATH)), exist_ok=True)
                tmp_c = CRITIC_PATH + ".tmp"
                shutil.copy2(staged_critic, tmp_c)
                os.replace(tmp_c, CRITIC_PATH)

            if staged_reranker and os.path.exists(staged_reranker):
                os.makedirs(os.path.dirname(os.path.abspath(RERANKER_PATH)), exist_ok=True)
                tmp_q = RERANKER_PATH + ".tmp"
                shutil.copy2(staged_reranker, tmp_q)
                os.replace(tmp_q, RERANKER_PATH)

            shutil.rmtree(next_dir, ignore_errors=True)
            status = "promoted"
        else:
            status = "rejected"
            snap_recorded = None

        with batch(con):
            con.execute(
                "INSERT INTO retrain_history(id, created_at, status, metrics_json, snapshot_dir) VALUES (?, ?, ?, ?, ?)",
                (sha1("retrain", time.time()), time.time(), status, json.dumps(metrics, ensure_ascii=False), snap_recorded),
            )

        emit_progress(100, f"Done ({status})", jp, progress_cb)
        res = {"status": status, "reasons": reasons, "snapshot_dir": snap_recorded, "metrics": metrics, "device": device_label}
        if cuda_fallback_reason:
            res["cuda_fallback_reason"] = cuda_fallback_reason
        return res
    finally:
        if close_con:
            con.close()


def train(args):
    jp = getattr(args, "json_progress", False)
    with isolate_stdout_for_json(jp) as proto_out:
        result = train_run(
            device=args.device,
            no_near_copies=bool(args.no_near_copies),
            fresh=bool(args.fresh),
            only=args.only,
            skip_dpo=bool(getattr(args, "skip_dpo", False)),
            force=bool(getattr(args, "force", False)),
            json_progress=jp,
        )
        if jp:
            proto_out.write(json.dumps(result, ensure_ascii=False) + "\n")
            proto_out.flush()
        else:
            print(f"\nRetrain {result['status']}: {result['reasons'] or 'all gates passed'} (backup={result['snapshot_dir']})", flush=True)


def rollback_cmd(args):
    CRITIC_PATH, RERANKER_PATH = _default_kb_paths()
    user_suite = _active_user_suite_dir()
    use_json = getattr(args, "json", False)
    with isolate_stdout_for_json(use_json) as proto_out:
        with connection(_active_v3_db_path()) as con:
            res = rollback_snapshot(
                args.snapshot,
                suite_dir=user_suite,
                critic_path=CRITIC_PATH,
                reranker_path=RERANKER_PATH,
                con=con,
            )
        if use_json:
            proto_out.write(json.dumps(res, ensure_ascii=False) + "\n")
            proto_out.flush()
        else:
            print(res)


def reset_base_cmd(args):
    CRITIC_PATH, RERANKER_PATH = _default_kb_paths()
    user_suite = _active_user_suite_dir()
    use_json = getattr(args, "json", False)
    with isolate_stdout_for_json(use_json) as proto_out:
        with connection(_active_v3_db_path()) as con:
            res = reset_to_base(
                suite_dir=user_suite,
                critic_path=CRITIC_PATH,
                reranker_path=RERANKER_PATH,
                con=con,
            )
        if use_json:
            proto_out.write(json.dumps(res, ensure_ascii=False) + "\n")
            proto_out.flush()
        else:
            print(res)


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)

    pf = sub.add_parser("folders")
    pf.add_argument("--json", action="store_true")

    pm = sub.add_parser("mark")
    pm.add_argument("--folder", required=True)
    mg = pm.add_mutually_exclusive_group(required=True)
    mg.add_argument("--done", action="store_true")
    mg.add_argument("--undone", action="store_true")
    pm.add_argument("--json", action="store_true")

    pr = sub.add_parser("rollback")
    pr.add_argument("--snapshot", required=True)
    pr.add_argument("--json", action="store_true")

    pb = sub.add_parser("reset-base")
    pb.add_argument("--json", action="store_true")

    for name in ("scan", "train"):
        p = sub.add_parser(name)
        p.add_argument("--no-near-copies", action="store_true", help="leave kept near-copies out")
        if name == "scan":
            p.add_argument("--json", action="store_true")
        else:
            p.add_argument("--fresh", action="store_true", help="build the corpus again")
            p.add_argument("--only", choices=list(TASKS))
            p.add_argument("--device", default="auto", choices=["auto", "cpu", "cuda"])
            p.add_argument("--skip-dpo", action="store_true")
            p.add_argument("--force", action="store_true", help="promote even if safety gate flags a warning")
            p.add_argument("--json-progress", action="store_true")

    a = ap.parse_args()
    {
        "folders": folders_cmd,
        "mark": mark_cmd,
        "rollback": rollback_cmd,
        "reset-base": reset_base_cmd,
        "scan": scan,
        "train": train,
    }[a.cmd](a)


if __name__ == "__main__":
    main()
