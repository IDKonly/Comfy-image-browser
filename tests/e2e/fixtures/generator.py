"""Deterministic synthetic PNG, WebP, JPEG, EXIF, corrupt, and 10k-corpus fixtures.

100% Python 3.12 standard library (`struct`, `zlib`, `json`, `concurrent.futures`).
"""

from __future__ import annotations

import json
import struct
import zlib
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable, Sequence

from .sample_prompts import (
    A1111_NEGATIVE_DEFAULT,
    SFW_PROMPTS,
    corpus_prompt_for_index,
    format_a1111_parameters,
)

PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"


# ---------------------------------------------------------------------------
# PNG builders
# ---------------------------------------------------------------------------

def png_chunk(kind: bytes, data: bytes, *, bad_crc: bool = False) -> bytes:
    if len(kind) != 4:
        raise ValueError(f"PNG chunk kind must be 4 bytes, got {kind!r}")
    crc = zlib.crc32(kind + data) & 0xFFFFFFFF
    if bad_crc:
        crc ^= 0x00000001
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", crc)


def text_chunk(keyword: str, value: str, *, encoding: str = "latin-1") -> bytes:
    kw_bytes = keyword.encode("latin-1")
    val_bytes = value.encode(encoding, errors="replace") if encoding != "utf-8" else value.encode("utf-8")
    return png_chunk(b"tEXt", kw_bytes + b"\x00" + val_bytes)


def ztxt_chunk(keyword: str, value: str, *, encoding: str = "latin-1") -> bytes:
    kw_bytes = keyword.encode("latin-1")
    raw = value.encode(encoding, errors="replace") if encoding != "utf-8" else value.encode("utf-8")
    compressed = zlib.compress(raw, level=6)
    return png_chunk(b"zTXt", kw_bytes + b"\x00\x00" + compressed)


def itxt_chunk(
    keyword: str,
    value: str,
    *,
    compressed: bool = False,
    lang: str = "",
    translated: str = "",
) -> bytes:
    kw_bytes = keyword.encode("latin-1")
    comp_flag = 1 if compressed else 0
    payload = value.encode("utf-8")
    if compressed:
        payload = zlib.compress(payload, level=6)
    data = (
        kw_bytes
        + b"\x00"
        + bytes([comp_flag, 0])
        + lang.encode("ascii")
        + b"\x00"
        + translated.encode("utf-8")
        + b"\x00"
        + payload
    )
    return png_chunk(b"iTXt", data)


_IDAT_CACHE: dict[tuple[int, int, tuple[int, ...]], bytes] = {}


def _build_idat_bytes(width: int, height: int, color: tuple[int, ...]) -> bytes:
    key = (width, height, color)
    cached = _IDAT_CACHE.get(key)
    if cached is not None:
        return cached
    pixel = bytes(color)
    row = b"\x00" + pixel * width
    raw = row * height
    compressed = zlib.compress(raw, level=1)
    if len(_IDAT_CACHE) < 128:
        _IDAT_CACHE[key] = compressed
    return compressed


def make_png(
    width: int = 64,
    height: int = 64,
    *,
    color: tuple[int, int, int] | tuple[int, int, int, int] = (64, 128, 192, 255),
    pre_idat_chunks: Sequence[bytes] = (),
    post_idat_chunks: Sequence[bytes] = (),
) -> bytes:
    if width <= 0 or height <= 0:
        raise ValueError("PNG dimensions must be positive")
    if len(color) == 4:
        color_type = 6  # RGBA
    elif len(color) == 3:
        color_type = 2  # RGB
    else:
        raise ValueError("color must be RGB 3-tuple or RGBA 4-tuple")

    ihdr = png_chunk(
        b"IHDR",
        struct.pack(">IIBBBBB", width, height, 8, color_type, 0, 0, 0),
    )
    idat = png_chunk(b"IDAT", _build_idat_bytes(width, height, color))
    iend = png_chunk(b"IEND", b"")

    parts = [PNG_SIGNATURE, ihdr, *pre_idat_chunks, idat, *post_idat_chunks, iend]
    return b"".join(parts)


def _encode_meta_chunk(
    keyword: str,
    value: str,
    chunk_type: str = "tEXt",
    *,
    compressed_itxt: bool = False,
    lang: str = "",
    translated: str = "",
) -> bytes:
    if chunk_type == "tEXt":
        return text_chunk(keyword, value, encoding="utf-8")
    if chunk_type == "zTXt":
        return ztxt_chunk(keyword, value, encoding="utf-8")
    if chunk_type == "iTXt":
        return itxt_chunk(
            keyword,
            value,
            compressed=compressed_itxt,
            lang=lang,
            translated=translated,
        )
    raise ValueError(f"Unsupported PNG text chunk type: {chunk_type!r}")


def make_comfy_png(
    *,
    positive: str = SFW_PROMPTS[0],
    negative: str = "lowres, bad anatomy",
    model: str = "sd_xl_base_1.0.safetensors",
    steps: int = 24,
    sampler: str = "euler",
    cfg: float = 6.5,
    seed: int = 424242,
    width: int = 64,
    height: int = 64,
    color: tuple[int, int, int, int] = (48, 112, 176, 255),
    chunk_type: str = "tEXt",
    trailing: bool = False,
    include_nan_inf: bool = False,
    korean_titles: bool = False,
    include_parameters: bool = False,
) -> bytes:
    pos_title = "긍정 프롬프트" if korean_titles else "CLIP Text Encode (Positive)"
    neg_title = "부정 프롬프트 (negative)" if korean_titles else "CLIP Text Encode (Negative)"

    prompt_graph: dict[str, object] = {
        "4": {
            "class_type": "CheckpointLoaderSimple",
            "inputs": {"ckpt_name": model},
            "_meta": {"title": "Load Checkpoint"},
        },
        "6": {
            "class_type": "CLIPTextEncode",
            "inputs": {"text": positive, "clip": ["4", 1]},
            "_meta": {"title": pos_title},
        },
        "7": {
            "class_type": "CLIPTextEncode",
            "inputs": {"text": negative, "clip": ["4", 1]},
            "_meta": {"title": neg_title},
        },
        "3": {
            "class_type": "KSampler",
            "inputs": {
                "seed": seed,
                "steps": steps,
                "cfg": cfg,
                "sampler_name": sampler,
                "scheduler": "normal",
                "denoise": 1.0,
                "model": ["4", 0],
                "positive": ["6", 0],
                "negative": ["7", 0],
                "latent_image": ["5", 0],
            },
            "_meta": {"title": "KSampler"},
        },
    }
    if include_nan_inf:
        prompt_graph["99"] = {
            "class_type": "DebugNode",
            "inputs": {"nan_val": "__NAN__", "inf_val": "__INF__", "ninf_val": "__NINF__"},
        }

    prompt_json = json.dumps(prompt_graph, ensure_ascii=False)
    if include_nan_inf:
        prompt_json = (
            prompt_json.replace('"__NAN__"', "NaN")
            .replace('"__INF__"', "Infinity")
            .replace('"__NINF__"', "-Infinity")
        )

    workflow_json = json.dumps(
        {
            "last_node_id": 9,
            "nodes": [
                {"id": 4, "type": "CheckpointLoaderSimple", "widgets_values": [model]},
                {"id": 6, "type": "CLIPTextEncode", "title": pos_title, "widgets_values": [positive]},
                {"id": 7, "type": "CLIPTextEncode", "title": neg_title, "widgets_values": [negative]},
                {"id": 3, "type": "KSampler", "widgets_values": [seed, "fixed", steps, cfg, sampler, "normal", 1.0]},
            ],
        },
        ensure_ascii=False,
    )

    chunks: list[bytes] = []
    if include_parameters:
        params = format_a1111_parameters(
            positive,
            negative=negative,
            steps=steps,
            sampler=sampler,
            cfg=cfg,
            seed=seed,
            width=width,
            height=height,
            model=model,
        )
        chunks.append(_encode_meta_chunk("parameters", params, chunk_type))
    chunks.append(_encode_meta_chunk("prompt", prompt_json, chunk_type))
    chunks.append(_encode_meta_chunk("workflow", workflow_json, chunk_type))

    if trailing:
        return make_png(width, height, color=color, post_idat_chunks=chunks)
    return make_png(width, height, color=color, pre_idat_chunks=chunks)


def make_a1111_png(
    *,
    positive: str = SFW_PROMPTS[0],
    negative: str = A1111_NEGATIVE_DEFAULT,
    steps: int = 28,
    sampler: str = "Euler a",
    cfg: float = 7.0,
    seed: int = 987654321,
    model: str = "animagineXL_v31",
    enhanced_prompt: str = "",
    width: int = 64,
    height: int = 64,
    color: tuple[int, int, int, int] = (120, 80, 200, 255),
    chunk_type: str = "tEXt",
    compressed_itxt: bool = False,
    lang: str = "",
    translated: str = "",
    trailing: bool = False,
) -> bytes:
    params = format_a1111_parameters(
        positive,
        negative=negative,
        steps=steps,
        sampler=sampler,
        cfg=cfg,
        seed=seed,
        width=width,
        height=height,
        model=model,
        enhanced_prompt=enhanced_prompt,
    )
    chunk = _encode_meta_chunk(
        "parameters",
        params,
        chunk_type,
        compressed_itxt=compressed_itxt,
        lang=lang,
        translated=translated,
    )
    if trailing:
        return make_png(width, height, color=color, post_idat_chunks=[chunk])
    return make_png(width, height, color=color, pre_idat_chunks=[chunk])


def make_trailing_chunk_png(
    *,
    positive: str = "1girl, trailing chunk test, silver hair",
    chunk_type: str = "iTXt",
    width: int = 48,
    height: int = 48,
) -> bytes:
    return make_a1111_png(
        positive=positive,
        width=width,
        height=height,
        chunk_type=chunk_type,
        trailing=True,
    )


def make_text_queue_png(
    *,
    queue_lines: int = 500,
    active_idx: int = 3,
    positive: str = "1girl, starry sky, lantern, masterpiece",
    negative: str = "lowres, bad anatomy",
    width: int = 64,
    height: int = 64,
    color: tuple[int, int, int, int] = (90, 150, 210, 255),
    chunk_type: str = "tEXt",
) -> bytes:
    """Create a PNG matching `shrink.rs` `TextQueueLine` schema with valid CRCs."""
    queue_text = "\n".join(
        f"queue line {i}, filler tag, more filler prompt token" for i in range(queue_lines)
    )
    params = format_a1111_parameters(
        positive,
        negative=negative,
        width=width,
        height=height,
    )
    prompt_graph = {
        "94": {
            "class_type": "TextQueueLine",
            "inputs": {"text": queue_text, "index": active_idx},
        },
        "11": {
            "class_type": "KSampler",
            "inputs": {"seed": 1, "steps": 20, "cfg": 7.0},
        },
    }
    workflow = {
        "nodes": [
            {
                "id": 94,
                "type": "TextQueueLine",
                "widgets_values": [queue_text, "random", active_idx, True, True, "default"],
            },
            {
                "id": 11,
                "type": "KSampler",
                "widgets_values": [1],
            },
        ]
    }
    chunks = [
        _encode_meta_chunk("parameters", params, chunk_type),
        _encode_meta_chunk("workflow", json.dumps(workflow), chunk_type),
        _encode_meta_chunk("prompt", json.dumps(prompt_graph), chunk_type),
    ]
    return make_png(width, height, color=color, pre_idat_chunks=chunks)


# ---------------------------------------------------------------------------
# EXIF (TIFF little-endian) builder matching convert.rs
# ---------------------------------------------------------------------------

def build_exif_bytes(
    *,
    workflow: str = "",
    prompt: str = "",
    parameters: str = "",
    software: str = "ComfyUI",
) -> bytes:
    """Build little-endian TIFF/EXIF bytes matching ComfyView `convert.rs`."""
    wf_bytes = workflow.encode("utf-8") + b"\x00"
    pr_bytes = prompt.encode("utf-8") + b"\x00"
    sw_bytes = software.encode("ascii", errors="replace") + b"\x00"

    try:
        param_bytes = parameters.encode("ascii")
        uc_bytes = b"ASCII\x00\x00\x00" + param_bytes
    except UnicodeEncodeError:
        uc_bytes = b"UNICODE\x00" + parameters.encode("utf-16-le")

    wf_inline = len(wf_bytes) <= 4
    pr_inline = len(pr_bytes) <= 4
    sw_inline = len(sw_bytes) <= 4

    # Header (8) + IFD0 count (2) + 4 entries (4*12) + next_ifd (4) = 62
    dptr = 62
    wf_off = 0 if wf_inline else dptr
    if not wf_inline:
        dptr += len(wf_bytes)
    pr_off = 0 if pr_inline else dptr
    if not pr_inline:
        dptr += len(pr_bytes)
    sw_off = 0 if sw_inline else dptr
    if not sw_inline:
        dptr += len(sw_bytes)

    exif_ifd_off = dptr
    dptr += 2 + 12 + 4  # ExifIFD count (2) + 1 entry (12) + next_ifd (4)
    uc_inline = len(uc_bytes) <= 4
    uc_off = 0 if uc_inline else dptr

    def ascii_entry(tag: int, data: bytes, off: int) -> bytes:
        if len(data) <= 4:
            padded = data.ljust(4, b"\x00")
            return struct.pack("<HHI", tag, 2, len(data)) + padded
        return struct.pack("<HHII", tag, 2, len(data), off)

    out = bytearray()
    out += b"II" + struct.pack("<HI", 42, 8)
    out += struct.pack("<H", 4)
    out += ascii_entry(0x010E, wf_bytes, wf_off)  # ImageDescription
    out += ascii_entry(0x010F, pr_bytes, pr_off)  # Make
    out += ascii_entry(0x0131, sw_bytes, sw_off)  # Software
    out += struct.pack("<HHII", 0x8769, 4, 1, exif_ifd_off)  # ExifIFDPointer
    out += struct.pack("<I", 0)

    if not wf_inline:
        out += wf_bytes
    if not pr_inline:
        out += pr_bytes
    if not sw_inline:
        out += sw_bytes

    out += struct.pack("<H", 1)
    if uc_inline:
        out += struct.pack("<HHI", 0x9286, 7, len(uc_bytes)) + uc_bytes.ljust(4, b"\x00")
    else:
        out += struct.pack("<HHII", 0x9286, 7, len(uc_bytes), uc_off)
    out += struct.pack("<I", 0)
    if not uc_inline:
        out += uc_bytes

    return bytes(out)


# ---------------------------------------------------------------------------
# WebP (VP8X + VP8L lossless + EXIF) builder
# ---------------------------------------------------------------------------

class _LsbBitWriter:
    def __init__(self) -> None:
        self._buf = bytearray()
        self._cur = 0
        self._nbits = 0

    def write_bits(self, val: int, count: int) -> None:
        for i in range(count):
            bit = (val >> i) & 1
            self._cur |= bit << self._nbits
            self._nbits += 1
            if self._nbits == 8:
                self._buf.append(self._cur)
                self._cur = 0
                self._nbits = 0

    def finish(self) -> bytes:
        if self._nbits > 0:
            self._buf.append(self._cur)
            self._cur = 0
            self._nbits = 0
        return bytes(self._buf)


def _riff_chunk(fourcc: bytes, payload: bytes) -> bytes:
    if len(fourcc) != 4:
        raise ValueError(f"FourCC must be 4 bytes, got {fourcc!r}")
    out = fourcc + struct.pack("<I", len(payload)) + payload
    if len(payload) % 2 == 1:
        out += b"\x00"
    return out


def make_webp(
    width: int = 64,
    height: int = 64,
    *,
    color: tuple[int, int, int] | tuple[int, int, int, int] = (64, 128, 192, 255),
    workflow: str = "",
    prompt: str = "",
    parameters: str = "",
    include_exif: bool = True,
) -> bytes:
    """Build a valid lossless VP8L WebP image with optional VP8X + EXIF chunk."""
    if not (1 <= width <= 16384 and 1 <= height <= 16384):
        raise ValueError("WebP dimensions must be in 1..16384")
    if len(color) == 3:
        r, g, b = color
        a = 255
    elif len(color) == 4:
        r, g, b, a = color
    else:
        raise ValueError("color must be RGB or RGBA tuple")

    alpha_used = 1 if a < 255 else 0

    bw = _LsbBitWriter()
    # VP8L signature 0x2f
    bw.write_bits(0x2F, 8)
    bw.write_bits(width - 1, 14)
    bw.write_bits(height - 1, 14)
    bw.write_bits(alpha_used, 1)
    bw.write_bits(0, 3)  # version = 0

    # No transforms, no color cache, no meta-huffman
    bw.write_bits(0, 1)
    bw.write_bits(0, 1)
    bw.write_bits(0, 1)

    # 5 single-symbol simple Huffman codes: Green, Red, Blue, Alpha, Distance
    for sym in (g, r, b, a):
        bw.write_bits(1, 1)  # is_simple_code = 1
        bw.write_bits(0, 1)  # num_symbols - 1 = 0 (1 symbol)
        bw.write_bits(1, 1)  # is_first_8bits = 1
        bw.write_bits(sym & 0xFF, 8)

    # Distance code: 1 symbol (0), 1-bit symbol
    bw.write_bits(1, 1)
    bw.write_bits(0, 1)
    bw.write_bits(0, 1)
    bw.write_bits(0, 1)

    vp8l_payload = bw.finish()

    has_exif = include_exif and bool(workflow or prompt or parameters)
    chunks: list[bytes] = []
    if has_exif or alpha_used:
        flags = (0x08 if has_exif else 0) | (0x10 if alpha_used else 0)
        vp8x_payload = (
            struct.pack("<I", flags)
            + (width - 1).to_bytes(3, "little")
            + (height - 1).to_bytes(3, "little")
        )
        chunks.append(_riff_chunk(b"VP8X", vp8x_payload))

    chunks.append(_riff_chunk(b"VP8L", vp8l_payload))

    if has_exif:
        exif_payload = build_exif_bytes(
            workflow=workflow,
            prompt=prompt,
            parameters=parameters,
        )
        chunks.append(_riff_chunk(b"EXIF", exif_payload))

    body = b"WEBP" + b"".join(chunks)
    return b"RIFF" + struct.pack("<I", len(body)) + body


# ---------------------------------------------------------------------------
# JPEG (SOF0 Baseline DCT + APP1 EXIF) builder
# ---------------------------------------------------------------------------

class _JpegBitWriter:
    def __init__(self) -> None:
        self._out = bytearray()
        self._cur = 0
        self._nbits = 0

    def write_bits(self, bits: int, length: int) -> None:
        for shift in range(length - 1, -1, -1):
            bit = (bits >> shift) & 1
            self._cur = (self._cur << 1) | bit
            self._nbits += 1
            if self._nbits == 8:
                self._emit_byte(self._cur)
                self._cur = 0
                self._nbits = 0

    def _emit_byte(self, byte_val: int) -> None:
        self._out.append(byte_val)
        if byte_val == 0xFF:
            self._out.append(0x00)

    def finish(self) -> bytes:
        if self._nbits > 0:
            pad = 8 - self._nbits
            self._cur = (self._cur << pad) | ((1 << pad) - 1)
            self._emit_byte(self._cur)
            self._cur = 0
            self._nbits = 0
        return bytes(self._out)


# Standard JPEG Luminance DC Huffman table (categories 0..11)
_STD_DC_LUM_BITS = bytes([0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0])
_STD_DC_LUM_VALS = bytes([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11])
_STD_DC_CODES: dict[int, tuple[int, int]] = {}


def _init_dc_codes() -> None:
    code = 0
    idx = 0
    for bit_len in range(1, 17):
        count = _STD_DC_LUM_BITS[bit_len - 1]
        for _ in range(count):
            sym = _STD_DC_LUM_VALS[idx]
            _STD_DC_CODES[sym] = (code, bit_len)
            code += 1
            idx += 1
        code <<= 1


_init_dc_codes()


def _encode_dc_diff(bw: _JpegBitWriter, diff: int) -> None:
    if diff == 0:
        code, length = _STD_DC_CODES[0]
        bw.write_bits(code, length)
        return
    mag = abs(diff)
    cat = mag.bit_length()
    code, length = _STD_DC_CODES[cat]
    bw.write_bits(code, length)
    if diff > 0:
        bw.write_bits(diff, cat)
    else:
        bw.write_bits(((1 << cat) - 1) + diff, cat)


def _rgb_to_ycbcr_dc(r: int, g: int, b: int) -> tuple[int, int, int]:
    y = round(0.299 * r + 0.587 * g + 0.114 * b)
    cb = round(128.0 - 0.168736 * r - 0.331264 * g + 0.5 * b)
    cr = round(128.0 + 0.5 * r - 0.418688 * g - 0.081312 * b)
    # With q0 = 8 in DQT, DC value = pixel_level - 128
    return (
        max(-128, min(127, y - 128)),
        max(-128, min(127, cb - 128)),
        max(-128, min(127, cr - 128)),
    )


def make_jpeg(
    width: int = 64,
    height: int = 64,
    *,
    color: tuple[int, int, int] = (64, 128, 192),
    workflow: str = "",
    prompt: str = "",
    parameters: str = "",
    include_exif: bool = True,
) -> bytes:
    """Build a valid Baseline DCT JPEG (`SOF0`) decodable for arbitrary dimensions."""
    if not (1 <= width <= 65535 and 1 <= height <= 65535):
        raise ValueError("JPEG dimensions must be in 1..65535")
    r, g, b = color[:3]

    out = bytearray(b"\xFF\xD8")  # SOI

    if include_exif and (workflow or prompt or parameters):
        exif_body = b"Exif\x00\x00" + build_exif_bytes(
            workflow=workflow,
            prompt=prompt,
            parameters=parameters,
        )
        out += b"\xFF\xE1" + struct.pack(">H", len(exif_body) + 2) + exif_body

    # DQT (table 0): q0=8 so DC coeff == level - 128, rest 16
    q_table = bytes([8] + [16] * 63)
    dqt_body = bytes([0]) + q_table
    out += b"\xFF\xDB" + struct.pack(">H", len(dqt_body) + 2) + dqt_body

    # SOF0: 3 components, 1x1 sampling each
    sof0_body = struct.pack(">BHHB", 8, height, width, 3) + bytes(
        [
            1, 0x11, 0,  # Y
            2, 0x11, 0,  # Cb
            3, 0x11, 0,  # Cr
        ]
    )
    out += b"\xFF\xC0" + struct.pack(">H", len(sof0_body) + 2) + sof0_body

    # DHT: DC table 0 (standard luminance) + AC table 0 (EOB symbol 0x00 only, code '0' len 1)
    dht_dc = bytes([0x00]) + _STD_DC_LUM_BITS + _STD_DC_LUM_VALS
    out += b"\xFF\xC4" + struct.pack(">H", len(dht_dc) + 2) + dht_dc

    ac_bits = bytes([1] + [0] * 15)
    ac_vals = bytes([0x00])
    dht_ac = bytes([0x10]) + ac_bits + ac_vals
    out += b"\xFF\xC4" + struct.pack(">H", len(dht_ac) + 2) + dht_ac

    # SOS
    sos_body = bytes([3, 1, 0x00, 2, 0x00, 3, 0x00, 0, 63, 0])
    out += b"\xFF\xDA" + struct.pack(">H", len(sos_body) + 2) + sos_body

    mcu_w = (width + 7) // 8
    mcu_h = (height + 7) // 8
    total_mcus = mcu_w * mcu_h
    dc_y, dc_cb, dc_cr = _rgb_to_ycbcr_dc(r, g, b)

    bw = _JpegBitWriter()
    # MCU 0
    for dc_val in (dc_y, dc_cb, dc_cr):
        _encode_dc_diff(bw, dc_val)
        bw.write_bits(0, 1)  # AC EOB
    # Remaining MCUs: zero DC diff + AC EOB
    zero_dc_code, zero_dc_len = _STD_DC_CODES[0]
    for _ in range(total_mcus - 1):
        for _ in range(3):
            bw.write_bits(zero_dc_code, zero_dc_len)
            bw.write_bits(0, 1)

    out += bw.finish()
    out += b"\xFF\xD9"  # EOI
    return bytes(out)


# ---------------------------------------------------------------------------
# Corrupt / edge-case / Unicode fixtures
# ---------------------------------------------------------------------------

def make_corrupt(kind: str) -> bytes:
    """Create deterministic corrupt or malformed media payloads."""
    if kind == "empty":
        return b""
    if kind == "truncated_png_mid_text":
        full = make_a1111_png(positive="1girl, truncated test")
        return full[:40]
    if kind == "truncated_png_no_iend":
        full = make_a1111_png(positive="1girl, missing iend")
        return full[:-12]
    if kind == "truncated_jpeg_no_eoi":
        full = make_jpeg(32, 32, parameters="1girl, truncated jpeg")
        return full[:-2]
    if kind == "truncated_webp_riff_mismatch":
        full = make_webp(32, 32, parameters="1girl, truncated webp")
        # Claim RIFF body is 1024 bytes larger than actual
        declared = struct.unpack("<I", full[4:8])[0] + 1024
        return b"RIFF" + struct.pack("<I", declared) + full[8:]
    if kind == "bad_crc_png":
        ihdr = png_chunk(b"IHDR", struct.pack(">IIBBBBB", 16, 16, 8, 6, 0, 0, 0))
        bad_txt = png_chunk(b"tEXt", b"parameters\x00corrupt crc prompt", bad_crc=True)
        idat = png_chunk(b"IDAT", _build_idat_bytes(16, 16, (10, 20, 30, 255)))
        iend = png_chunk(b"IEND", b"")
        return PNG_SIGNATURE + ihdr + bad_txt + idat + iend
    if kind == "implausible_chunk_len_png":
        ihdr = png_chunk(b"IHDR", struct.pack(">IIBBBBB", 16, 16, 8, 6, 0, 0, 0))
        bogus = struct.pack(">I", 0x7FFFFFFF) + b"tEXt" + b"parameters\x00oops"
        return PNG_SIGNATURE + ihdr + bogus
    if kind == "misnamed_jpeg_as_png":
        return make_jpeg(24, 24, parameters="1girl, actually a jpeg")
    raise ValueError(f"Unknown corrupt fixture kind: {kind!r}")


def create_unicode_fixtures(base_dir: Path) -> list[Path]:
    """Write deterministic Unicode/Korean/special-char filenames under `base_dir`."""
    rel_paths = [
        "한글_폴더/별빛_이미지_01.png",
        "한글 폴더 (테스트)/[특수문자] & 이미지_02.png",
        "日本語_フォルダ/桜_画像_03.webp",
        "spaced folder/copy (1) [final].jpg",
    ]
    created: list[Path] = []
    for idx, rel in enumerate(rel_paths):
        p = base_dir / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        if p.suffix == ".png":
            data = make_a1111_png(
                positive=f"1girl, 한글 테스트, unicode_fixture_{idx}",
                chunk_type="iTXt",
            )
        elif p.suffix == ".webp":
            data = make_webp(
                32,
                32,
                prompt=f"unicode_webp_{idx}",
                parameters=f"1girl, 桜, unicode_webp_{idx}",
            )
        else:
            data = make_jpeg(
                32,
                32,
                parameters=f"1girl, special path fixture_{idx}",
            )
        p.write_bytes(data)
        created.append(p)
    return created


# ---------------------------------------------------------------------------
# Fast 10,000-image synthetic corpus generator
# ---------------------------------------------------------------------------

@dataclass(frozen=True)
class CorpusStats:
    root: Path
    count: int
    total_bytes: int
    subdirs: int
    batch_size: int


def generate_corpus_10k(
    root_dir: Path,
    *,
    count: int = 10_000,
    subdirs: int = 10,
    batch_size: int = 5,
    max_workers: int = 8,
) -> CorpusStats:
    """Generate `count` deterministic synthetic PNGs rapidly (<3s for 10k files)."""
    root_dir.mkdir(parents=True, exist_ok=True)
    subdir_names = [f"set_{i:02d}" if i < subdirs - 1 else "한글_세트" for i in range(subdirs)]
    subdir_paths = [root_dir / name for name in subdir_names]
    for sd in subdir_paths:
        sd.mkdir(parents=True, exist_ok=True)

    prefix = PNG_SIGNATURE + png_chunk(
        b"IHDR", struct.pack(">IIBBBBB", 16, 16, 8, 2, 0, 0, 0)
    )
    suffix = (
        png_chunk(b"IDAT", _build_idat_bytes(16, 16, (64, 128, 192)))
        + png_chunk(b"IEND", b"")
    )

    # Pre-build parameter payloads per batch to minimize Python string/CRC work
    unique_batches = (count + batch_size - 1) // max(1, batch_size)
    batch_chunks: list[bytes] = []
    for b_idx in range(unique_batches):
        prompt = corpus_prompt_for_index(b_idx * batch_size, batch_size=batch_size)
        params = (
            f"{prompt}\nNegative prompt: lowres\n"
            f"Steps: 20, Sampler: Euler a, CFG scale: 7, Seed: {1000 + b_idx}, Size: 16x16, Model: test_xl"
        )
        batch_chunks.append(text_chunk("parameters", params, encoding="utf-8"))

    # Also prebuild special per-index chunks for rare/NSFW stride indices (29, 47)
    def build_bytes(idx: int) -> bytes:
        if idx % 29 == 0 or idx % 47 == 0:
            prompt = corpus_prompt_for_index(idx, batch_size=batch_size)
            params = (
                f"{prompt}\nNegative prompt: lowres\n"
                f"Steps: 20, Sampler: Euler a, CFG scale: 7, Seed: {1000 + idx}, Size: 16x16, Model: test_xl"
            )
            chunk = text_chunk("parameters", params, encoding="utf-8")
        else:
            chunk = batch_chunks[idx // max(1, batch_size)]
        return prefix + chunk + suffix

    def write_range(start: int, end: int) -> int:
        total = 0
        for idx in range(start, end):
            sd = subdir_paths[idx % subdirs]
            data = build_bytes(idx)
            fp = sd / f"img_{idx:05d}.png"
            with open(fp, "wb") as f:
                f.write(data)
            total += len(data)
        return total

    chunk_size = max(1, (count + max_workers - 1) // max_workers)
    ranges = [(s, min(count, s + chunk_size)) for s in range(0, count, chunk_size)]

    total_bytes = 0
    with ThreadPoolExecutor(max_workers=max_workers) as pool:
        for size_sum in pool.map(lambda r: write_range(r[0], r[1]), ranges):
            total_bytes += size_sum

    return CorpusStats(
        root=root_dir,
        count=count,
        total_bytes=total_bytes,
        subdirs=subdirs,
        batch_size=batch_size,
    )
