"""Opaque-box binary, SQLite v3, settings.json, HTTP/SSE, and JSON-RPC 2.0 oracles.

100% Python 3.12 standard library.
"""

from __future__ import annotations

import collections
import hashlib
import http.client
import json
import os
import queue
import re
import socket
import sqlite3
import struct
import subprocess
import threading
import time
import urllib.parse
import zlib
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable, Sequence

from .process_utils import ProcessTracker

PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
MAX_PNG_CHUNK = 256 * 1024 * 1024


class OracleError(AssertionError):
    """Base assertion error raised by E2E oracles."""


class ImageFormatError(OracleError):
    """Raised when an image file fails structural/CRC/format validation."""


# ---------------------------------------------------------------------------
# 1. SQLite v3 Oracle
# ---------------------------------------------------------------------------

class SqliteV3Oracle:
    """Read-only inspector for `.image_manager_v3.db` and its FTS5/v3 contracts."""

    REQUIRED_IMAGE_COLUMNS = frozenset(
        {
            "id",
            "path",
            "name",
            "folder",
            "mtime",
            "size",
            "width",
            "height",
            "batch_key",
            "model",
            "sampler",
            "steps",
            "cfg",
            "seed",
            "has_metadata",
            "has_enhanced",
            "is_nsfw",
            "prompt_summary",
            "negative_summary",
        }
    )
    FORBIDDEN_INLINE_IMAGE_COLUMNS = frozenset(
        {"raw", "raw_metadata", "prompt", "negative_prompt", "enhanced_prompt"}
    )
    REQUIRED_IMAGE_PROMPTS_COLUMNS = frozenset(
        {"image_id", "prompt", "negative_prompt", "enhanced_prompt"}
    )
    REQUIRED_IMAGE_RAW_COLUMNS = frozenset({"image_id", "raw_metadata"})
    REQUIRED_IMAGE_TAGS_COLUMNS = frozenset({"image_id", "tag"})
    REQUIRED_TAG_COUNTS_COLUMNS = frozenset({"tag", "count"})
    REQUIRED_FTS_COLUMNS = frozenset({"name", "prompt", "negative_prompt"})

    def __init__(self, db_path: Path | str, *, timeout: float = 5.0) -> None:
        p = Path(db_path)
        if p.is_dir():
            p = p / ".image_manager_v3.db"
        if not p.is_file():
            raise OracleError(f"SQLite v3 database does not exist: {p}")
        self.db_path = p.resolve()
        uri = self.db_path.as_uri() + "?mode=ro"
        self.conn = sqlite3.connect(uri, uri=True, timeout=timeout)
        self.conn.row_factory = sqlite3.Row

    def close(self) -> None:
        try:
            self.conn.close()
        except sqlite3.Error:
            pass

    def __enter__(self) -> SqliteV3Oracle:
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()

    def _tables(self) -> dict[str, str]:
        rows = self.conn.execute(
            "SELECT name, COALESCE(sql, '') AS sql FROM sqlite_master WHERE type='table'"
        ).fetchall()
        return {str(r["name"]): str(r["sql"]) for r in rows}

    def _columns(self, table: str) -> list[str]:
        rows = self.conn.execute(f"PRAGMA table_info({table})").fetchall()
        return [str(r["name"]) for r in rows]

    def assert_v3_schema(self) -> None:
        mode_row = self.conn.execute("PRAGMA journal_mode").fetchone()
        mode = str(mode_row[0]).lower() if mode_row else ""
        if mode != "wal":
            raise OracleError(f"Expected SQLite journal_mode='wal', got {mode!r}")

        tables = self._tables()
        for req in (
            "images",
            "image_prompts",
            "image_raw",
            "image_tags",
            "tag_counts",
            "image_fts",
        ):
            if req not in tables:
                raise OracleError(f"Missing required v3 table {req!r}; found {sorted(tables)}")

        fts_sql = tables["image_fts"].lower()
        if "fts5" not in fts_sql:
            raise OracleError(f"Table image_fts is not an FTS5 virtual table: {tables['image_fts']!r}")
        fts_cols = set(self._columns("image_fts"))
        missing_fts_cols = sorted(self.REQUIRED_FTS_COLUMNS - fts_cols)
        if missing_fts_cols:
            raise OracleError(f"Table 'image_fts' missing v3 columns: {missing_fts_cols}")

        img_cols = set(self._columns("images"))
        missing_cols = sorted(self.REQUIRED_IMAGE_COLUMNS - img_cols)
        if missing_cols:
            raise OracleError(f"Table 'images' missing v3 columns: {missing_cols}")
        forbidden_cols = sorted(self.FORBIDDEN_INLINE_IMAGE_COLUMNS & img_cols)
        if forbidden_cols:
            raise OracleError(
                f"Table 'images' must not inline normalized columns: {forbidden_cols}"
            )

        prompts_cols = set(self._columns("image_prompts"))
        missing_prompts = sorted(self.REQUIRED_IMAGE_PROMPTS_COLUMNS - prompts_cols)
        if missing_prompts:
            raise OracleError(f"Table 'image_prompts' missing v3 columns: {missing_prompts}")

        raw_cols = set(self._columns("image_raw"))
        if "raw" in raw_cols:
            raise OracleError(
                "Table 'image_raw' uses legacy 'raw' column instead of 'raw_metadata'"
            )
        missing_raw = sorted(self.REQUIRED_IMAGE_RAW_COLUMNS - raw_cols)
        if missing_raw:
            raise OracleError(f"Table 'image_raw' missing v3 columns: {missing_raw}")

        tag_cols = set(self._columns("image_tags"))
        missing_tags = sorted(self.REQUIRED_IMAGE_TAGS_COLUMNS - tag_cols)
        if missing_tags:
            raise OracleError(f"Table 'image_tags' missing v3 columns: {missing_tags}")

        tag_counts_cols = set(self._columns("tag_counts"))
        missing_tag_counts = sorted(self.REQUIRED_TAG_COUNTS_COLUMNS - tag_counts_cols)
        if missing_tag_counts:
            raise OracleError(f"Table 'tag_counts' missing v3 columns: {missing_tag_counts}")

        nocase_indexed_cols: set[str] = set()
        for idx_row in self.conn.execute("PRAGMA index_list(images)").fetchall():
            if idx_row["partial"]:
                continue
            idx_name = str(idx_row["name"]).replace('"', '""')
            for col_row in self.conn.execute(f'PRAGMA index_xinfo("{idx_name}")').fetchall():
                col_name = col_row["name"]
                if (
                    col_name is not None
                    and int(col_row["key"]) == 1
                    and int(col_row["seqno"]) == 0
                    and str(col_row["coll"]).upper() == "NOCASE"
                ):
                    nocase_indexed_cols.add(str(col_name).lower())

        if "path" not in nocase_indexed_cols:
            raise OracleError("Missing COLLATE NOCASE index on images(path)")
        if "folder" not in nocase_indexed_cols:
            raise OracleError("Missing COLLATE NOCASE index on images(folder)")

    def assert_normalized_paths(self) -> None:
        rows = self.conn.execute("SELECT path, folder FROM images").fetchall()
        for r in rows:
            p = str(r["path"] or "")
            f = str(r["folder"] or "")
            if "\\" in p:
                raise OracleError(f"Backslash found in normalized images.path: {p!r}")
            if "\\" in f:
                raise OracleError(f"Backslash found in normalized images.folder: {f!r}")
            if f.endswith("/") and len(f) > 1 and not (len(f) == 3 and f[1:3] == ":/"):
                raise OracleError(f"Unexpected trailing slash in images.folder: {f!r}")

    def query_fts(self, fts_expr: str) -> list[dict[str, Any]]:
        fts_cols = set(self._columns("image_fts"))
        img_cols = set(self._columns("images"))
        has_prompts = "image_prompts" in self._tables()
        select_clause = (
            "SELECT i.*, p.prompt, p.negative_prompt, p.enhanced_prompt "
            if has_prompts
            else "SELECT i.* "
        )
        prompts_join = (
            "LEFT JOIN image_prompts p ON p.image_id = i.id "
            if has_prompts
            else ""
        )
        if "path" in fts_cols:
            sql = (
                f"{select_clause}FROM image_fts f "
                "JOIN images i ON i.path = f.path "
                f"{prompts_join}"
                "WHERE image_fts MATCH ?"
            )
        elif "image_id" in fts_cols and "id" in img_cols:
            sql = (
                f"{select_clause}FROM image_fts f "
                "JOIN images i ON i.id = f.image_id "
                f"{prompts_join}"
                "WHERE image_fts MATCH ?"
            )
        else:
            join_col = "i.id" if "id" in img_cols else "i.rowid"
            sql = (
                f"{select_clause}FROM image_fts f "
                f"JOIN images i ON {join_col} = f.rowid "
                f"{prompts_join}"
                "WHERE image_fts MATCH ?"
            )
        rows = self.conn.execute(sql, (fts_expr,)).fetchall()
        return [dict(r) for r in rows]

    def assert_batch_keys(self) -> None:
        rows = self.conn.execute(
            "SELECT COALESCE(p.prompt, '') AS prompt, i.batch_key "
            "FROM images i "
            "LEFT JOIN image_prompts p ON p.image_id = i.id"
        ).fetchall()
        by_prompt: dict[str, set[Any]] = {}
        for r in rows:
            trimmed = str(r["prompt"] or "").strip()
            bk = r["batch_key"]
            if not trimmed:
                if bk not in (None, 0, ""):
                    raise OracleError(f"Empty prompt should have empty/zero batch_key, got {bk!r}")
                continue
            if bk in (None, 0, ""):
                raise OracleError(f"Non-empty prompt missing batch_key: {trimmed!r}")
            by_prompt.setdefault(trimmed, set()).add(bk)
        for prompt, keys in by_prompt.items():
            if len(keys) != 1:
                raise OracleError(
                    f"Identical trimmed prompt produced inconsistent batch_keys {keys}: {prompt!r}"
                )

    def assert_no_orphans(self) -> None:
        img_cols = set(self._columns("images"))
        for child in ("image_prompts", "image_raw", "image_tags"):
            cols = set(self._columns(child))
            if "path" in cols:
                cnt = self.conn.execute(
                    f"SELECT COUNT(*) FROM {child} c "
                    "LEFT JOIN images i ON i.path = c.path WHERE i.path IS NULL"
                ).fetchone()[0]
            elif "image_id" in cols and "id" in img_cols:
                cnt = self.conn.execute(
                    f"SELECT COUNT(*) FROM {child} c "
                    "LEFT JOIN images i ON i.id = c.image_id WHERE i.id IS NULL"
                ).fetchone()[0]
            elif "image_id" in cols:
                cnt = self.conn.execute(
                    f"SELECT COUNT(*) FROM {child} c "
                    "LEFT JOIN images i ON i.rowid = c.image_id WHERE i.rowid IS NULL"
                ).fetchone()[0]
            else:
                raise OracleError(f"Cannot verify FK orphan check for {child}: cols={sorted(cols)}")
            if cnt != 0:
                raise OracleError(f"Found {cnt} orphan rows in {child}")

        fts_cols = set(self._columns("image_fts"))
        if "path" in fts_cols:
            fts_cnt = self.conn.execute(
                "SELECT COUNT(*) FROM image_fts f "
                "LEFT JOIN images i ON i.path = f.path WHERE i.path IS NULL"
            ).fetchone()[0]
        elif "image_id" in fts_cols and "id" in img_cols:
            fts_cnt = self.conn.execute(
                "SELECT COUNT(*) FROM image_fts f "
                "LEFT JOIN images i ON i.id = f.image_id WHERE i.id IS NULL"
            ).fetchone()[0]
        elif "id" in img_cols:
            fts_cnt = self.conn.execute(
                "SELECT COUNT(*) FROM image_fts f "
                "LEFT JOIN images i ON i.id = f.rowid WHERE i.id IS NULL"
            ).fetchone()[0]
        else:
            fts_cnt = self.conn.execute(
                "SELECT COUNT(*) FROM image_fts f "
                "LEFT JOIN images i ON i.rowid = f.rowid WHERE i.rowid IS NULL"
            ).fetchone()[0]
        if fts_cnt != 0:
            raise OracleError(f"Found {fts_cnt} orphan rows in image_fts")


# ---------------------------------------------------------------------------
# 2. Binary Image & EXIF Oracle (PNG / WebP / JPEG)
# ---------------------------------------------------------------------------

@dataclass(frozen=True)
class PngTextChunk:
    kind: str
    keyword: str
    text: str
    raw_payload: bytes
    is_after_idat: bool
    compressed: bool = False
    language: str = ""
    translated: str = ""

    @property
    def is_ascii_only(self) -> bool:
        return self.text.isascii()


@dataclass
class PngInspection:
    width: int
    height: int
    bit_depth: int
    color_type: int
    chunk_kinds: list[str]
    idat_sha256: str
    text_chunks: list[PngTextChunk]
    text_map: dict[str, str]

    def trailing_text_chunks(self) -> list[PngTextChunk]:
        return [c for c in self.text_chunks if c.is_after_idat]

    def assert_text_chunk_ascii_only(self, kind: str = "tEXt") -> None:
        for c in self.text_chunks:
            if c.kind == kind and not c.is_ascii_only:
                raise ImageFormatError(
                    f"PNG {kind} chunk {c.keyword!r} contains non-ASCII text"
                )

    def assert_text_queue_shrunk(self, expected_prompt: str) -> None:
        checked = False
        if "prompt" in self.text_map:
            prompt_obj = json.loads(self.text_map["prompt"])
            if isinstance(prompt_obj, dict):
                for node in prompt_obj.values():
                    if isinstance(node, dict) and node.get("class_type") == "TextQueueLine":
                        checked = True
                        inputs = node.get("inputs", {})
                        if inputs.get("text") != expected_prompt:
                            raise ImageFormatError(
                                f"prompt TextQueueLine.inputs.text={inputs.get('text')!r} != {expected_prompt!r}"
                            )
                        if "index" in inputs and inputs.get("index") != 0:
                            raise ImageFormatError(
                                f"prompt TextQueueLine.inputs.index={inputs.get('index')!r} != 0"
                            )
        if "workflow" in self.text_map:
            wf_obj = json.loads(self.text_map["workflow"])
            nodes = wf_obj.get("nodes", []) if isinstance(wf_obj, dict) else []
            for node in nodes:
                if isinstance(node, dict) and node.get("type") == "TextQueueLine":
                    checked = True
                    wv = node.get("widgets_values", [])
                    if not wv or wv[0] != expected_prompt:
                        raise ImageFormatError(
                            f"workflow TextQueueLine.widgets_values[0]={wv[:1]!r} != {expected_prompt!r}"
                        )
        if not checked:
            raise ImageFormatError("No TextQueueLine node found to verify shrunk state")

    def assert_trailing_chunks_present(self) -> None:
        if not self.trailing_text_chunks():
            raise ImageFormatError("Expected at least one text chunk after IDAT")


@dataclass
class ExifInspection:
    endian: str
    workflow: str = ""
    prompt: str = ""
    software: str = ""
    parameters: str = ""
    raw_ifd0: dict[int, Any] = field(default_factory=dict)
    raw_exif_ifd: dict[int, Any] = field(default_factory=dict)

    def assert_exif_symmetry(
        self,
        *,
        expected_workflow: str | None = None,
        expected_prompt: str | None = None,
        expected_parameters: str | None = None,
    ) -> None:
        if expected_workflow is not None and self.workflow != expected_workflow:
            raise ImageFormatError(
                f"EXIF ImageDescription/workflow mismatch: {self.workflow!r} != {expected_workflow!r}"
            )
        if expected_prompt is not None and self.prompt != expected_prompt:
            raise ImageFormatError(
                f"EXIF Make/prompt mismatch: {self.prompt!r} != {expected_prompt!r}"
            )
        if expected_parameters is not None and self.parameters != expected_parameters:
            raise ImageFormatError(
                f"EXIF UserComment/parameters mismatch: {self.parameters!r} != {expected_parameters!r}"
            )


@dataclass
class WebpInspection:
    width: int
    height: int
    riff_size: int
    chunks: list[str]
    has_vp8: bool
    has_vp8l: bool
    has_vp8x: bool
    vp8x_flags: int
    exif_bytes: bytes | None
    exif: ExifInspection | None


@dataclass
class JpegInspection:
    width: int
    height: int
    markers: list[int]
    exif_bytes: bytes | None
    exif: ExifInspection | None


def _read_bytes(path_or_bytes: Path | str | bytes | bytearray) -> bytes:
    if isinstance(path_or_bytes, (bytes, bytearray)):
        return bytes(path_or_bytes)
    return Path(path_or_bytes).read_bytes()


def _latin1_or_utf8(raw: bytes) -> str:
    try:
        return raw.decode("utf-8")
    except UnicodeDecodeError:
        return raw.decode("latin-1")


class ImageOracle:
    """Strict pure-stdlib inspector for PNG, WebP, JPEG, and EXIF."""

    @staticmethod
    def parse_png(path_or_bytes: Path | str | bytes | bytearray) -> PngInspection:
        buf = _read_bytes(path_or_bytes)
        if not buf.startswith(PNG_SIGNATURE):
            raise ImageFormatError("Missing PNG 8-byte signature")

        pos = 8
        n = len(buf)
        chunk_kinds: list[str] = []
        idat_parts: list[bytes] = []
        text_chunks: list[PngTextChunk] = []
        text_map: dict[str, str] = {}
        width = height = bit_depth = color_type = 0
        seen_idat = False
        seen_iend = False

        while pos < n:
            if pos + 8 > n:
                raise ImageFormatError(f"Truncated PNG chunk header at offset {pos}")
            length = struct.unpack(">I", buf[pos : pos + 4])[0]
            kind_bytes = buf[pos + 4 : pos + 8]
            if length > MAX_PNG_CHUNK:
                raise ImageFormatError(f"Implausible PNG chunk length {length} for {kind_bytes!r}")
            end = pos + 8 + length
            if end + 4 > n:
                raise ImageFormatError(
                    f"Truncated PNG chunk {kind_bytes!r} (need {end + 4}, have {n})"
                )
            data = buf[pos + 8 : end]
            crc_stored = struct.unpack(">I", buf[end : end + 4])[0]
            crc_calc = zlib.crc32(kind_bytes + data) & 0xFFFFFFFF
            if crc_stored != crc_calc:
                raise ImageFormatError(
                    f"PNG CRC mismatch in {kind_bytes!r}: stored=0x{crc_stored:08x}, calc=0x{crc_calc:08x}"
                )

            kind = kind_bytes.decode("latin-1")
            chunk_kinds.append(kind)
            if not chunk_kinds or (len(chunk_kinds) == 1 and kind != "IHDR"):
                raise ImageFormatError(f"First PNG chunk must be IHDR, got {kind!r}")

            if kind == "IHDR":
                if len(data) != 13:
                    raise ImageFormatError(f"Invalid IHDR length {len(data)}")
                width, height, bit_depth, color_type, _, _, _ = struct.unpack(">IIBBBBB", data)
            elif kind == "IDAT":
                seen_idat = True
                idat_parts.append(data)
            elif kind in ("tEXt", "zTXt", "iTXt"):
                nul = data.find(b"\x00")
                if nul < 0:
                    raise ImageFormatError(f"Malformed {kind} chunk without keyword NUL")
                kw = data[:nul].decode("latin-1")
                rest = data[nul + 1 :]
                lang = ""
                translated = ""
                comp = False
                if kind == "tEXt":
                    txt = _latin1_or_utf8(rest).rstrip("\x00")
                elif kind == "zTXt":
                    if len(rest) < 1 or rest[0] != 0:
                        raise ImageFormatError("Unsupported zTXt compression method")
                    comp = True
                    try:
                        txt = _latin1_or_utf8(zlib.decompress(rest[1:])).rstrip("\x00")
                    except zlib.error as exc:
                        raise ImageFormatError(f"zTXt zlib error: {exc}") from exc
                else:
                    if len(rest) < 2:
                        raise ImageFormatError("Truncated iTXt header")
                    comp_flag = rest[0]
                    comp_method = rest[1]
                    comp = comp_flag == 1
                    after_flags = rest[2:]
                    n1 = after_flags.find(b"\x00")
                    if n1 < 0:
                        raise ImageFormatError("Malformed iTXt missing language NUL")
                    lang = after_flags[:n1].decode("ascii", errors="replace")
                    after_lang = after_flags[n1 + 1 :]
                    n2 = after_lang.find(b"\x00")
                    if n2 < 0:
                        raise ImageFormatError("Malformed iTXt missing translated keyword NUL")
                    translated = after_lang[:n2].decode("utf-8", errors="replace")
                    payload = after_lang[n2 + 1 :]
                    if comp_flag == 1:
                        if comp_method != 0:
                            raise ImageFormatError(f"Unsupported iTXt compression method {comp_method}")
                        try:
                            payload = zlib.decompress(payload)
                        except zlib.error as exc:
                            raise ImageFormatError(f"iTXt zlib error: {exc}") from exc
                    elif comp_flag != 0:
                        raise ImageFormatError(f"Unsupported iTXt compression flag {comp_flag}")
                    txt = payload.decode("utf-8", errors="replace").rstrip("\x00")

                tc = PngTextChunk(
                    kind=kind,
                    keyword=kw,
                    text=txt,
                    raw_payload=rest,
                    is_after_idat=seen_idat,
                    compressed=comp,
                    language=lang,
                    translated=translated,
                )
                text_chunks.append(tc)
                text_map.setdefault(kw, txt)
            elif kind == "IEND":
                seen_iend = True
                pos = end + 4
                break

            pos = end + 4

        if not seen_idat:
            raise ImageFormatError("Missing PNG IDAT chunk")
        if not seen_iend:
            raise ImageFormatError("Missing PNG IEND chunk")
        if pos != n:
            raise ImageFormatError(f"Trailing {n - pos} bytes after PNG IEND")

        idat_digest = hashlib.sha256(b"".join(idat_parts)).hexdigest()
        return PngInspection(
            width=width,
            height=height,
            bit_depth=bit_depth,
            color_type=color_type,
            chunk_kinds=chunk_kinds,
            idat_sha256=idat_digest,
            text_chunks=text_chunks,
            text_map=text_map,
        )

    @staticmethod
    def parse_exif(exif_bytes: bytes) -> ExifInspection:
        data = exif_bytes[6:] if exif_bytes.startswith(b"Exif\x00\x00") else exif_bytes
        if len(data) < 8:
            raise ImageFormatError("EXIF/TIFF header too short")
        endian_sig = data[:2]
        if endian_sig == b"II":
            endian = "<"
        elif endian_sig == b"MM":
            endian = ">"
        else:
            raise ImageFormatError(f"Invalid TIFF byte order: {endian_sig!r}")
        magic, ifd0_off = struct.unpack(endian + "HI", data[2:8])
        if magic != 42:
            raise ImageFormatError(f"Invalid TIFF magic {magic}")

        type_sizes = {1: 1, 2: 1, 3: 2, 4: 4, 5: 8, 7: 1, 9: 4, 10: 8}

        def read_ifd(offset: int) -> dict[int, tuple[int, int, bytes]]:
            if offset + 2 > len(data):
                raise ImageFormatError(f"Truncated IFD at offset {offset}")
            count = struct.unpack(endian + "H", data[offset : offset + 2])[0]
            entries: dict[int, tuple[int, int, bytes]] = {}
            pos = offset + 2
            for _ in range(count):
                if pos + 12 > len(data):
                    raise ImageFormatError("Truncated IFD entry")
                tag, typ, cnt = struct.unpack(endian + "HHI", data[pos : pos + 8])
                val_slot = data[pos + 8 : pos + 12]
                unit = type_sizes.get(typ, 1)
                total_len = cnt * unit
                if total_len <= 4:
                    raw = val_slot[:total_len]
                else:
                    val_off = struct.unpack(endian + "I", val_slot)[0]
                    if val_off + total_len > len(data):
                        raise ImageFormatError(
                            f"EXIF tag 0x{tag:04x} offset {val_off}+{total_len} out of bounds ({len(data)})"
                        )
                    raw = data[val_off : val_off + total_len]
                entries[tag] = (typ, cnt, raw)
                pos += 12
            return entries

        ifd0 = read_ifd(ifd0_off)
        raw_ifd0 = {t: v[2] for t, v in ifd0.items()}

        def decode_ascii(entry: tuple[int, int, bytes] | None) -> str:
            if entry is None:
                return ""
            return entry[2].rstrip(b"\x00").decode("utf-8", errors="replace")

        workflow = decode_ascii(ifd0.get(0x010E))
        prompt = decode_ascii(ifd0.get(0x010F))
        software = decode_ascii(ifd0.get(0x0131))

        exif_ifd: dict[int, tuple[int, int, bytes]] = {}
        raw_exif_ifd: dict[int, Any] = {}
        parameters = ""
        if 0x8769 in ifd0:
            typ, cnt, raw_ptr = ifd0[0x8769]
            if len(raw_ptr) == 4:
                exif_off = struct.unpack(endian + "I", raw_ptr)[0]
                exif_ifd = read_ifd(exif_off)
                raw_exif_ifd = {t: v[2] for t, v in exif_ifd.items()}
                if 0x9286 in exif_ifd:
                    uc_raw = exif_ifd[0x9286][2]
                    if uc_raw.startswith(b"ASCII\x00\x00\x00"):
                        parameters = uc_raw[8:].rstrip(b"\x00").decode("utf-8", errors="replace")
                    elif uc_raw.startswith(b"UNICODE\x00"):
                        codec = "utf-16-le" if endian == "<" else "utf-16-be"
                        parameters = uc_raw[8:].decode(codec, errors="replace").rstrip("\x00")
                    else:
                        parameters = uc_raw.rstrip(b"\x00").decode("utf-8", errors="replace")

        return ExifInspection(
            endian="little" if endian == "<" else "big",
            workflow=workflow,
            prompt=prompt,
            software=software,
            parameters=parameters,
            raw_ifd0=raw_ifd0,
            raw_exif_ifd=raw_exif_ifd,
        )

    @classmethod
    def parse_webp(cls, path_or_bytes: Path | str | bytes | bytearray) -> WebpInspection:
        buf = _read_bytes(path_or_bytes)
        if len(buf) < 12 or buf[:4] != b"RIFF" or buf[8:12] != b"WEBP":
            raise ImageFormatError("Not a valid RIFF/WEBP file")
        riff_size = struct.unpack("<I", buf[4:8])[0]
        if len(buf) < riff_size + 8:
            raise ImageFormatError(
                f"Truncated WebP: file size {len(buf)} < riff_size + 8 ({riff_size + 8})"
            )

        pos = 12
        end_limit = riff_size + 8
        chunks: list[str] = []
        has_vp8 = has_vp8l = has_vp8x = False
        vp8x_flags = 0
        width = height = 0
        exif_bytes: bytes | None = None

        while pos + 8 <= end_limit:
            fourcc = buf[pos : pos + 4].decode("latin-1")
            size = struct.unpack("<I", buf[pos + 4 : pos + 8])[0]
            data_start = pos + 8
            data_end = data_start + size
            if data_end > end_limit or data_end > len(buf):
                raise ImageFormatError(f"Truncated WebP chunk {fourcc!r}")
            payload = buf[data_start:data_end]
            chunks.append(fourcc)

            if fourcc == "VP8X" and len(payload) >= 10:
                has_vp8x = True
                vp8x_flags = struct.unpack("<I", payload[:4])[0]
                width = int.from_bytes(payload[4:7], "little") + 1
                height = int.from_bytes(payload[7:10], "little") + 1
            elif fourcc == "VP8L" and len(payload) >= 5:
                has_vp8l = True
                if payload[0] != 0x2F:
                    raise ImageFormatError(f"Invalid VP8L signature byte 0x{payload[0]:02x}")
                bits = struct.unpack("<I", payload[1:5])[0]
                if width == 0:
                    width = (bits & 0x3FFF) + 1
                    height = ((bits >> 14) & 0x3FFF) + 1
            elif fourcc == "VP8 " and len(payload) >= 10:
                has_vp8 = True
                if payload[3:6] == b"\x9d\x01\x2a" and width == 0:
                    w_raw, h_raw = struct.unpack("<HH", payload[6:10])
                    width = w_raw & 0x3FFF
                    height = h_raw & 0x3FFF
            elif fourcc == "EXIF":
                exif_bytes = payload

            pos = data_end + (size & 1)

        exif = cls.parse_exif(exif_bytes) if exif_bytes else None
        return WebpInspection(
            width=width,
            height=height,
            riff_size=riff_size,
            chunks=chunks,
            has_vp8=has_vp8,
            has_vp8l=has_vp8l,
            has_vp8x=has_vp8x,
            vp8x_flags=vp8x_flags,
            exif_bytes=exif_bytes,
            exif=exif,
        )

    @classmethod
    def parse_jpeg(cls, path_or_bytes: Path | str | bytes | bytearray) -> JpegInspection:
        buf = _read_bytes(path_or_bytes)
        if len(buf) < 4 or buf[:2] != b"\xFF\xD8":
            raise ImageFormatError("Missing JPEG SOI marker")
        if buf[-2:] != b"\xFF\xD9":
            raise ImageFormatError("Missing JPEG EOI marker")

        pos = 2
        n = len(buf)
        markers: list[int] = [0xD8]
        width = height = 0
        exif_bytes: bytes | None = None

        while pos < n - 1:
            if buf[pos] != 0xFF:
                pos += 1
                continue
            while pos < n and buf[pos] == 0xFF:
                pos += 1
            if pos >= n:
                break
            marker = buf[pos]
            pos += 1
            if marker == 0x00:
                continue
            markers.append(marker)
            if marker == 0xD9:
                break
            if 0xD0 <= marker <= 0xD7 or marker == 0x01:
                continue
            if pos + 2 > n:
                raise ImageFormatError(f"Truncated JPEG marker 0x{marker:02X}")
            seg_len = struct.unpack(">H", buf[pos : pos + 2])[0]
            if seg_len < 2 or pos + seg_len > n:
                raise ImageFormatError(f"Invalid JPEG segment length {seg_len} for 0x{marker:02X}")
            seg = buf[pos + 2 : pos + seg_len]
            if marker in (0xC0, 0xC1, 0xC2) and len(seg) >= 5:
                height, width = struct.unpack(">HH", seg[1:5])
            elif marker == 0xE1 and seg.startswith(b"Exif\x00\x00"):
                exif_bytes = seg[6:]
            pos += seg_len
            if marker == 0xDA:  # SOS: entropy stream until EOI
                markers.append(0xD9)
                break

        exif = cls.parse_exif(exif_bytes) if exif_bytes else None
        return JpegInspection(
            width=width,
            height=height,
            markers=markers,
            exif_bytes=exif_bytes,
            exif=exif,
        )

    @classmethod
    def assert_dimensions(cls, path: Path | str, expected_w: int, expected_h: int) -> None:
        buf = Path(path).read_bytes()
        if buf.startswith(PNG_SIGNATURE):
            info = cls.parse_png(buf)
            w, h = info.width, info.height
        elif buf.startswith(b"RIFF") and len(buf) > 12 and buf[8:12] == b"WEBP":
            info = cls.parse_webp(buf)
            w, h = info.width, info.height
        elif buf.startswith(b"\xFF\xD8"):
            info = cls.parse_jpeg(buf)
            w, h = info.width, info.height
        else:
            raise ImageFormatError(f"Unknown image signature for {path}")
        if (w, h) != (expected_w, expected_h):
            raise ImageFormatError(
                f"{path}: dimensions ({w}, {h}) != expected ({expected_w}, {expected_h})"
            )

    @staticmethod
    def assert_mtime_preserved(path: Path | str, expected_mtime_s: float, *, tol_s: float = 2.0) -> None:
        actual = Path(path).stat().st_mtime
        if abs(actual - expected_mtime_s) > tol_s:
            raise OracleError(
                f"{path}: mtime {actual:.3f} drifted from expected {expected_mtime_s:.3f} by > {tol_s}s"
            )


# ---------------------------------------------------------------------------
# 3. Settings Oracle (settings.json + secret leakage check)
# ---------------------------------------------------------------------------

_SECRET_KEY_RE = re.compile(
    r"(password|token|apikey|api_key|apisecret|api_secret|accesstoken|access_token|"
    r"accesssecret|access_secret|passphrase|secret)",
    re.IGNORECASE,
)


class SettingsOracle:
    """Validates unified `settings.json`, atomic temp cleanup, and zero plaintext secrets."""

    def __init__(self, path_or_dir: Path | str) -> None:
        p = Path(path_or_dir)
        if p.is_dir():
            self.app_data_dir = p
            self.settings_path = p / "settings.json"
        else:
            self.app_data_dir = p.parent
            self.settings_path = p
        if not self.settings_path.is_file():
            raise OracleError(f"settings.json does not exist at {self.settings_path}")
        raw = self.settings_path.read_text(encoding="utf-8")
        data = json.loads(raw)
        if not isinstance(data, dict):
            raise OracleError(f"settings.json root must be JSON object, got {type(data).__name__}")
        self.data: dict[str, Any] = data

    def assert_no_temp_artifacts(self) -> None:
        leftovers = [
            f.name
            for f in self.app_data_dir.iterdir()
            if f.is_file()
            and (
                f.name.endswith(".tmp")
                or f.name.endswith(".part")
                or "settings.json." in f.name
            )
        ]
        if leftovers:
            raise OracleError(f"Leftover atomic temp files in {self.app_data_dir}: {leftovers}")

    def assert_no_plaintext_secrets(self) -> None:
        leaked: list[str] = []

        def walk(obj: Any, prefix: str) -> None:
            if isinstance(obj, dict):
                for k, v in obj.items():
                    path = f"{prefix}.{k}" if prefix else str(k)
                    if _SECRET_KEY_RE.search(str(k)) and isinstance(v, str) and v.strip():
                        leaked.append(path)
                    else:
                        walk(v, path)
            elif isinstance(obj, list):
                for idx, item in enumerate(obj):
                    walk(item, f"{prefix}[{idx}]")

        walk(self.data, "")
        if leaked:
            raise OracleError(f"Plaintext secret values found in settings.json: {leaked}")

    def assert_has_keys(self, *keys: str) -> None:
        missing = [k for k in keys if k not in self.data]
        if missing:
            raise OracleError(f"settings.json missing expected keys: {missing}")


def _read_log_tail(log_path: Path | None, *, max_chars: int = 2000) -> str:
    if log_path is None or not log_path.is_file():
        return ""
    try:
        text = log_path.read_text(encoding="utf-8", errors="replace")
    except OSError as exc:
        return f"<unreadable {log_path}: {exc}>"
    if len(text) > max_chars:
        return "...(truncated)...\n" + text[-max_chars:]
    return text


def wait_for_gpui_ready(
    proc: subprocess.Popen[Any],
    app_data_dir: Path,
    err_log: Path | None = None,
    out_log: Path | None = None,
    timeout: float = 20.0,
    poll_interval: float = 0.1,
    min_images: int = 0,
    settings_pred: Callable[[dict[str, Any]], bool] | None = None,
) -> dict[str, Any]:
    """Poll until a launched GPUI desktop process has valid settings.json and WAL SQLite v3 DB."""
    settings_file = app_data_dir / "settings.json"
    db_file = app_data_dir / ".image_manager_v3.db"
    deadline = time.monotonic() + timeout
    last_reason = "poll not started"

    while True:
        rc = proc.poll()
        if rc is not None and rc != 0:
            err_txt = _read_log_tail(err_log, max_chars=4000)
            out_txt = _read_log_tail(out_log, max_chars=2000)
            details = [f"gpui-app exited prematurely with code {rc}"]
            if err_txt:
                details.append(f"stderr:\n{err_txt}")
            if out_txt:
                details.append(f"stdout:\n{out_txt}")
            raise AssertionError("\n".join(details))

        data: dict[str, Any] | None = None
        if not settings_file.is_file():
            last_reason = f"settings.json not found at {settings_file}"
        else:
            try:
                raw_settings = settings_file.read_text(encoding="utf-8")
                parsed = json.loads(raw_settings)
                if not isinstance(parsed, dict):
                    last_reason = f"settings.json root is {type(parsed).__name__}, expected dict"
                elif settings_pred is not None and not settings_pred(parsed):
                    last_reason = (
                        f"settings_pred returned False "
                        f"(session={parsed.get('session')!r})"
                    )
                else:
                    data = parsed
            except (OSError, json.JSONDecodeError, TypeError, ValueError) as exc:
                last_reason = f"settings.json read/parse error: {exc}"

        if data is not None:
            if not db_file.is_file():
                last_reason = f"SQLite v3 DB not found at {db_file}"
            else:
                try:
                    with SqliteV3Oracle(db_file, timeout=1.0) as oracle:
                        mode_row = oracle.conn.execute("PRAGMA journal_mode").fetchone()
                        mode = str(mode_row[0]).lower() if mode_row else ""
                        if mode != "wal":
                            last_reason = f"SQLite journal_mode={mode!r}, expected 'wal'"
                        else:
                            cnt = int(
                                oracle.conn.execute("SELECT COUNT(*) FROM images").fetchone()[0]
                            )
                            if cnt < min_images:
                                last_reason = (
                                    f"SQLite images count={cnt} < min_images={min_images}"
                                )
                            else:
                                return data
                except (sqlite3.Error, OracleError, OSError, TypeError, ValueError) as exc:
                    last_reason = f"SQLite v3 readiness probe error: {exc}"

        if rc == 0:
            err_txt = _read_log_tail(err_log, max_chars=4000)
            out_txt = _read_log_tail(out_log, max_chars=2000)
            details = [f"gpui-app exited prematurely (rc=0) before readiness: {last_reason}"]
            if err_txt:
                details.append(f"stderr:\n{err_txt}")
            if out_txt:
                details.append(f"stdout:\n{out_txt}")
            raise AssertionError("\n".join(details))

        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        time.sleep(min(poll_interval, remaining))

    err_tail = _read_log_tail(err_log, max_chars=2000)
    out_tail = _read_log_tail(out_log, max_chars=1000)
    diag = [
        f"Timed out after {timeout:.1f}s waiting for GPUI readiness in {app_data_dir}",
        f"  proc.poll()={proc.poll()!r}",
        f"  settings_exists={settings_file.is_file()} ({settings_file})",
        f"  db_exists={db_file.is_file()} ({db_file})",
        f"  min_images={min_images}",
        f"  last_reason={last_reason}",
    ]
    if err_tail:
        diag.append(f"  stderr_tail:\n{err_tail}")
    if out_tail:
        diag.append(f"  stdout_tail:\n{out_tail}")
    raise AssertionError("\n".join(diag))


# ---------------------------------------------------------------------------
# 4. Mobile & NAS HTTP / SSE Client
# ---------------------------------------------------------------------------

@dataclass
class HttpResponse:
    status: int
    reason: str
    headers: dict[str, str]
    raw_headers: list[tuple[str, str]]
    body: bytes

    def text(self) -> str:
        return self.body.decode("utf-8", errors="replace")

    def json(self) -> Any:
        return json.loads(self.body.decode("utf-8"))


@dataclass
class SseEvent:
    event: str
    data: str
    id: str | None = None

    def json(self) -> Any:
        return json.loads(self.data)


class SseStream:
    """Line-incremental SSE reader over a live http.client.HTTPResponse."""

    def __init__(self, conn: http.client.HTTPConnection, resp: http.client.HTTPResponse) -> None:
        self._conn = conn
        self._resp = resp
        fp_raw = getattr(getattr(resp, "fp", None), "raw", None)
        self._sock: socket.socket | None = getattr(fp_raw, "_sock", None) or conn.sock
        self._events: queue.Queue[SseEvent | BaseException | None] = queue.Queue()
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._reader_loop, daemon=True)
        self._thread.start()

    def _reader_loop(self) -> None:
        event_name = "message"
        data_lines: list[str] = []
        last_event_id: str | None = None
        try:
            while not self._stop.is_set():
                line_bytes = self._resp.readline()
                if not line_bytes:
                    break
                line = line_bytes.decode("utf-8", errors="replace").rstrip("\r\n")
                if line == "":
                    if data_lines:
                        self._events.put(
                            SseEvent(
                                event=event_name,
                                data="\n".join(data_lines),
                                id=last_event_id,
                            )
                        )
                    event_name = "message"
                    data_lines = []
                    continue
                if line.startswith(":"):
                    continue
                if ":" in line:
                    field_name, value = line.split(":", 1)
                    if value.startswith(" "):
                        value = value[1:]
                else:
                    field_name, value = line, ""
                if field_name == "event":
                    event_name = value
                elif field_name == "data":
                    data_lines.append(value)
                elif field_name == "id":
                    if "\x00" not in value:
                        last_event_id = value
        except BaseException as exc:
            if not self._stop.is_set():
                self._events.put(exc)
        finally:
            self._events.put(None)

    def next_event(self, timeout: float = 5.0) -> SseEvent:
        try:
            item = self._events.get(timeout=timeout)
        except queue.Empty as exc:
            raise TimeoutError(f"Timed out waiting for SSE event after {timeout}s") from exc
        if item is None:
            raise EOFError("SSE stream closed before next event")
        if isinstance(item, BaseException):
            raise item
        return item

    def close(self) -> None:
        self._stop.set()
        fp_raw = getattr(getattr(self._resp, "fp", None), "raw", None)
        sock = self._sock or getattr(fp_raw, "_sock", None) or getattr(self._conn, "sock", None)
        if sock is not None:
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            real_close = getattr(sock, "_real_close", None)
            try:
                if callable(real_close):
                    real_close()
                else:
                    sock.close()
            except OSError:
                pass
        try:
            self._conn.close()
        except OSError:
            pass
        if self._thread.is_alive():
            self._thread.join(timeout=0.5)
        try:
            self._resp.close()
        except Exception:
            pass

    def __enter__(self) -> SseStream:
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()


class MobileFeedClient:
    """HTTP + SSE client using http.client for raw Host/Origin/Cookie control."""

    def __init__(
        self,
        host: str,
        port: int,
        *,
        default_host_header: str | None = None,
        bearer_token: str | None = None,
        cookie: str | None = None,
        timeout: float = 10.0,
    ) -> None:
        self.host = host
        self.port = port
        self.default_host_header = default_host_header or f"{host}:{port}"
        self.bearer_token = bearer_token
        self.cookie = cookie
        self.timeout = timeout

    def _build_headers(
        self,
        extra: dict[str, str] | None = None,
        *,
        host_header: str | None = None,
        origin: str | None = None,
        include_auth: bool = True,
    ) -> dict[str, str]:
        hdrs: dict[str, str] = {"Host": host_header if host_header is not None else self.default_host_header}
        if origin is not None:
            hdrs["Origin"] = origin
        if include_auth:
            if self.bearer_token:
                hdrs["Authorization"] = f"Bearer {self.bearer_token}"
            if self.cookie:
                hdrs["Cookie"] = self.cookie
        if extra:
            for k, v in extra.items():
                key_lower = k.lower()
                for existing in [ek for ek in hdrs if ek.lower() == key_lower]:
                    del hdrs[existing]
                hdrs[k] = v
        return hdrs

    def request(
        self,
        method: str,
        path: str,
        *,
        body: bytes | str | None = None,
        headers: dict[str, str] | None = None,
        host_header: str | None = None,
        origin: str | None = None,
        include_auth: bool = True,
    ) -> HttpResponse:
        payload = body.encode("utf-8") if isinstance(body, str) else body
        hdrs = self._build_headers(
            headers,
            host_header=host_header,
            origin=origin,
            include_auth=include_auth,
        )
        conn = http.client.HTTPConnection(self.host, self.port, timeout=self.timeout)
        try:
            conn.request(method, path, body=payload, headers=hdrs)
            resp = conn.getresponse()
            raw_hdrs = resp.getheaders()
            hdr_map = {k.lower(): v for k, v in raw_hdrs}
            data = resp.read()
            return HttpResponse(
                status=resp.status,
                reason=resp.reason,
                headers=hdr_map,
                raw_headers=raw_hdrs,
                body=data,
            )
        finally:
            conn.close()

    @staticmethod
    def assert_no_cors(resp: HttpResponse) -> None:
        for k, _ in resp.raw_headers:
            if k.lower() == "access-control-allow-origin":
                raise OracleError("Unexpected Access-Control-Allow-Origin CORS header present")

    def login(self, password: str, *, host_header: str | None = None) -> HttpResponse:
        body = urllib.parse.urlencode({"password": password})
        resp = self.request(
            "POST",
            "/login",
            body=body,
            headers={"Content-Type": "application/x-www-form-urlencoded"},
            host_header=host_header,
            include_auth=False,
        )
        for hdr_name, hdr_val in resp.raw_headers:
            if hdr_name.lower() != "set-cookie":
                continue
            first_part = hdr_val.split(";", 1)[0].strip()
            if first_part.startswith("cv_session="):
                val = first_part[len("cv_session=") :]
                if password and password in val:
                    raise OracleError("cv_session cookie leaked raw password")
                if val:
                    self.cookie = first_part
                else:
                    self.cookie = None
        return resp

    def get_root(self, *, host_header: str | None = None) -> HttpResponse:
        return self.request("GET", "/", host_header=host_header)

    def get_state(self, *, host_header: str | None = None) -> HttpResponse:
        return self.request("GET", "/api/state", host_header=host_header)

    def get_subfolders(self, path: str) -> HttpResponse:
        qs = urllib.parse.urlencode({"path": path})
        return self.request("GET", f"/api/subfolders?{qs}")

    def get_images(
        self,
        folder: str,
        *,
        sfw: bool = False,
        sort: str | None = None,
        offset: int = 0,
        limit: int = 60,
        tail: bool = False,
        locate: str | None = None,
        after: str | None = None,
        before: str | None = None,
        q: str | None = None,
    ) -> HttpResponse:
        params: dict[str, str] = {
            "folder": folder,
            "offset": str(offset),
            "limit": str(limit),
        }
        if sfw:
            params["sfw"] = "1"
        if sort:
            params["sort"] = sort
        if tail:
            params["tail"] = "1"
        if locate:
            params["locate"] = locate
        if after:
            params["after"] = after
        if before:
            params["before"] = before
        if q:
            params["q"] = q
        return self.request("GET", f"/api/images?{urllib.parse.urlencode(params)}")

    def get_info(self, path: str) -> HttpResponse:
        return self.request("GET", f"/api/info?{urllib.parse.urlencode({'path': path})}")

    def get_image(self, path: str, *, dl: bool = False) -> HttpResponse:
        params: dict[str, str] = {"path": path}
        if dl:
            params["dl"] = "1"
        return self.request("GET", f"/api/image?{urllib.parse.urlencode(params)}")

    def get_thumb(self, path: str, *, size: int | None = None) -> HttpResponse:
        params: dict[str, str] = {"path": path}
        if size is not None:
            params["size"] = str(size)
        return self.request("GET", f"/api/thumb?{urllib.parse.urlencode(params)}")

    def post_action(
        self,
        action: str,
        *,
        path: str | None = None,
        paths: Sequence[str] | None = None,
        prev_action: str | None = None,
    ) -> HttpResponse:
        payload: dict[str, Any] = {"action": action}
        if path is not None:
            payload["path"] = path
        if paths is not None:
            payload["paths"] = list(paths)
        if prev_action is not None:
            payload["prevAction"] = prev_action
        return self.request(
            "POST",
            "/api/action",
            body=json.dumps(payload),
            headers={"Content-Type": "application/json"},
        )

    def post_upload(
        self,
        folder: str,
        name: str,
        data: bytes,
        *,
        mtime_ms: int | None = None,
        content_length: int | None = None,
    ) -> HttpResponse:
        params: dict[str, str] = {"folder": folder, "name": name}
        if mtime_ms is not None:
            params["mtime"] = str(mtime_ms)
        hdrs: dict[str, str] = {"Content-Type": "application/octet-stream"}
        if content_length is not None:
            hdrs["Content-Length"] = str(content_length)
        return self.request(
            "POST",
            f"/api/upload?{urllib.parse.urlencode(params)}",
            body=data,
            headers=hdrs,
        )

    def get_list(self, folder: str, *, recursive: bool = False) -> HttpResponse:
        params = {"folder": folder}
        if recursive:
            params["recursive"] = "1"
        return self.request("GET", f"/api/list?{urllib.parse.urlencode(params)}")

    def post_meta(self, paths: Sequence[str]) -> HttpResponse:
        return self.request(
            "POST",
            "/api/meta",
            body=json.dumps({"paths": list(paths)}),
            headers={"Content-Type": "application/json"},
        )

    def post_dims(self, paths: Sequence[str]) -> HttpResponse:
        return self.request(
            "POST",
            "/api/dims",
            body=json.dumps({"paths": list(paths)}),
            headers={"Content-Type": "application/json"},
        )

    def get_tree(self, path: str) -> HttpResponse:
        return self.request("GET", f"/api/tree?{urllib.parse.urlencode({'path': path})}")

    def open_sse(
        self,
        path: str = "/api/feed",
        *,
        query: dict[str, str] | None = None,
        host_header: str | None = None,
        timeout: float = 10.0,
    ) -> SseStream:
        target = path
        if query:
            target = f"{path}?{urllib.parse.urlencode(query)}"
        hdrs = self._build_headers(
            {"Accept": "text/event-stream"},
            host_header=host_header,
        )
        conn = http.client.HTTPConnection(self.host, self.port, timeout=timeout)
        conn.request("GET", target, headers=hdrs)
        resp = conn.getresponse()
        if resp.status != 200:
            body = resp.read().decode("utf-8", errors="replace")
            conn.close()
            raise OracleError(f"SSE endpoint {target} returned HTTP {resp.status}: {body}")
        return SseStream(conn, resp)


# ---------------------------------------------------------------------------
# 5. Resident JSON-RPC 2.0 Client (ml_worker.py)
# ---------------------------------------------------------------------------

class JsonRpcError(RuntimeError):
    def __init__(self, code: int, message: str, data: Any = None) -> None:
        super().__init__(f"JSON-RPC error {code}: {message}")
        self.code = code
        self.message = message
        self.data = data


class JsonRpcClient:
    """Newline-delimited JSON-RPC 2.0 stdio client with lossy UTF-8 stderr capture."""

    def __init__(
        self,
        cmd: Sequence[str | Path],
        *,
        cwd: Path | str | None = None,
        env: dict[str, str] | None = None,
        tracker: ProcessTracker | None = None,
    ) -> None:
        self._own_tracker = tracker is None
        self._tracker = tracker or ProcessTracker(use_job_object=True)
        self.proc = self._tracker.spawn(
            cmd,
            cwd=cwd,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=0,
            text=False,
        )
        self._next_id = 1
        self._lock = threading.Lock()
        self._write_lock = threading.Lock()
        self._pending: dict[int, queue.Queue[dict[str, Any]]] = {}
        self.notifications: queue.Queue[dict[str, Any]] = queue.Queue()
        self._stderr_lines: collections.deque[str] = collections.deque(maxlen=2000)
        self._stderr_lock = threading.Lock()
        self._stop = threading.Event()
        self._eof = False

        self._stdout_thread = threading.Thread(target=self._read_stdout, daemon=True)
        self._stderr_thread = threading.Thread(target=self._read_stderr, daemon=True)
        self._stdout_thread.start()
        self._stderr_thread.start()

    @property
    def pid(self) -> int:
        return int(self.proc.pid)

    def _read_stdout(self) -> None:
        assert self.proc.stdout is not None
        try:
            while not self._stop.is_set():
                raw = self.proc.stdout.readline()
                if not raw:
                    break
                line = raw.decode("utf-8", errors="replace").strip()
                if not line:
                    continue
                try:
                    msg = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if isinstance(msg, dict) and "id" in msg and msg["id"] is not None:
                    req_id = msg["id"]
                    with self._lock:
                        q = self._pending.get(req_id)
                    if q is not None:
                        q.put(msg)
                elif isinstance(msg, dict):
                    self.notifications.put(msg)
        finally:
            with self._lock:
                self._eof = True
                for q in self._pending.values():
                    q.put({"_eof": True})

    def _read_stderr(self) -> None:
        assert self.proc.stderr is not None
        while not self._stop.is_set():
            raw = self.proc.stderr.readline()
            if not raw:
                break
            decoded = raw.decode("utf-8", errors="replace").rstrip("\r\n")
            with self._stderr_lock:
                self._stderr_lines.append(decoded)

    def stderr_lines(self) -> list[str]:
        with self._stderr_lock:
            return list(self._stderr_lines)

    def stderr_text(self) -> str:
        return "\n".join(self.stderr_lines())

    def call(
        self,
        method: str,
        params: dict[str, Any] | list[Any] | None = None,
        *,
        timeout: float = 30.0,
    ) -> Any:
        if self.proc.stdin is None:
            raise RuntimeError("JSON-RPC process stdin closed")
        with self._lock:
            if self._eof:
                raise EOFError(
                    f"JSON-RPC worker already exited before calling {method!r}. stderr={self.stderr_text()!r}"
                )
            req_id = self._next_id
            self._next_id += 1
            resp_q: queue.Queue[dict[str, Any]] = queue.Queue()
            self._pending[req_id] = resp_q

        payload: dict[str, Any] = {"jsonrpc": "2.0", "id": req_id, "method": method}
        if params is not None:
            payload["params"] = params
        encoded = (json.dumps(payload, ensure_ascii=False) + "\n").encode("utf-8")

        try:
            with self._write_lock:
                self.proc.stdin.write(encoded)
                self.proc.stdin.flush()
            try:
                msg = resp_q.get(timeout=timeout)
            except queue.Empty as exc:
                raise TimeoutError(
                    f"JSON-RPC call {method!r} (id={req_id}) timed out after {timeout}s"
                ) from exc
            if msg.get("_eof"):
                raise EOFError(
                    f"JSON-RPC worker exited before responding to {method!r}. stderr={self.stderr_text()!r}"
                )
            if msg.get("jsonrpc") != "2.0":
                raise OracleError(f"Invalid jsonrpc version in response: {msg!r}")
            if "error" in msg and msg["error"] is not None:
                err = msg["error"]
                raise JsonRpcError(
                    int(err.get("code", -32000)),
                    str(err.get("message", "Unknown error")),
                    err.get("data"),
                )
            return msg.get("result")
        finally:
            with self._lock:
                self._pending.pop(req_id, None)

    def wait_notification(
        self,
        predicate: Callable[[dict[str, Any]], bool] | None = None,
        *,
        timeout: float = 10.0,
    ) -> dict[str, Any]:
        deadline = time.monotonic() + timeout
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(f"Timed out waiting for JSON-RPC notification after {timeout}s")
            try:
                msg = self.notifications.get(timeout=remaining)
            except queue.Empty as exc:
                raise TimeoutError(f"Timed out waiting for JSON-RPC notification after {timeout}s") from exc
            if predicate is None or predicate(msg):
                return msg

    def close(self, *, timeout: float = 5.0) -> None:
        self._stop.set()
        if self.proc.stdin is not None:
            try:
                self.proc.stdin.close()
            except OSError:
                pass
        if self._own_tracker:
            self._tracker.terminate_all(timeout=timeout)
            self._tracker.assert_no_zombies(timeout=2.0)
        else:
            self._tracker.terminate(self.proc, timeout=timeout)
        for t in (self._stdout_thread, self._stderr_thread):
            if t.is_alive():
                t.join(timeout=1.0)

    def __enter__(self) -> JsonRpcClient:
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()
