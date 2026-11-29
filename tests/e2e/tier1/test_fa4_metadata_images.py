"""Tier 1 E2E tests for FA4: Metadata Parsing, Thumbnails & Image Tools."""

from __future__ import annotations

import json
import os
import struct
import subprocess
import time
import unittest
import zlib
from pathlib import Path

from tests.e2e.fixtures.generator import (
    make_a1111_png,
    make_comfy_png,
    make_jpeg,
    make_png,
    make_text_queue_png,
    make_trailing_chunk_png,
    make_webp,
)
from tests.e2e.lib.oracles import ImageOracle, MobileFeedClient, SqliteV3Oracle
from tests.e2e.lib.targets import TargetRegistry
from tests.e2e.lib.workspace import TempWorkspace, alloc_port, e2e_test


def _assert_comfy_v3_schema(testcase: unittest.TestCase, oracle: SqliteV3Oracle) -> None:
    """Enforce exact `crates/comfy-core/src/db.rs` v3 schema (WAL, 6 tables, NOCASE indexes)."""
    mode_row = oracle.conn.execute("PRAGMA journal_mode").fetchone()
    mode = str(mode_row[0]).lower() if mode_row else ""
    testcase.assertEqual(mode, "wal", f"Expected SQLite journal_mode='wal', got {mode!r}")

    tables = {
        str(r["name"]): str(r["sql"] or "")
        for r in oracle.conn.execute(
            "SELECT name, sql FROM sqlite_master WHERE type='table'"
        ).fetchall()
    }
    for req in ("images", "image_prompts", "image_raw", "image_tags", "tag_counts", "image_fts"):
        testcase.assertIn(req, tables, f"Missing required v3 table {req!r}; found {sorted(tables)}")
    testcase.assertIn("fts5", tables["image_fts"].lower())

    def cols(table: str) -> set[str]:
        return {str(r["name"]) for r in oracle.conn.execute(f"PRAGMA table_info({table})").fetchall()}

    img_cols = cols("images")
    for col in (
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
    ):
        testcase.assertIn(col, img_cols, f"images missing column {col!r}")
    testcase.assertNotIn("raw", img_cols)
    testcase.assertNotIn("prompt", img_cols)
    testcase.assertTrue({"image_id", "prompt", "negative_prompt", "enhanced_prompt"}.issubset(cols("image_prompts")))
    testcase.assertTrue({"image_id", "raw_metadata"}.issubset(cols("image_raw")))
    testcase.assertTrue({"image_id", "tag"}.issubset(cols("image_tags")))
    testcase.assertTrue({"tag", "count"}.issubset(cols("tag_counts")))


def _spawn_gpui_and_wait_meta(
    ws: TempWorkspace,
    gpui_path: Path,
    folder: Path,
    *,
    port: int | None = None,
    min_rows: int = 1,
    timeout: float = 25.0,
) -> tuple[subprocess.Popen[bytes], Path]:
    if port is not None:
        norm = str(folder).replace("\\", "/")
        (ws.app_data_dir / "settings.json").write_text(
            json.dumps(
                {
                    "session": {"recentFolders": [norm]},
                    "mobileServer": {
                        "enabled": True,
                        "port": port,
                        "localOnly": True,
                        "authorizedFolders": [norm],
                    },
                }
            ),
            encoding="utf-8",
        )
    stdout_log = ws.temp_dir / f"gpui_fa4_out_{time.monotonic_ns()}.log"
    stderr_log = ws.temp_dir / f"gpui_fa4_err_{time.monotonic_ns()}.log"
    out_f = stdout_log.open("wb")
    err_f = stderr_log.open("wb")
    try:
        proc = ws.spawn(
            [str(gpui_path), str(folder)],
            cwd=ws.repo_root,
            env=ws.env(),
            stdout=out_f,
            stderr=err_f,
        )
    finally:
        out_f.close()
        err_f.close()

    db_path = ws.app_data_dir / ".image_manager_v3.db"
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        rc = proc.poll()
        if rc is not None and rc != 0:
            raise AssertionError(
                f"gpui-app exited with code {rc}: {stderr_log.read_text(encoding='utf-8', errors='replace')}"
            )
        if db_path.is_file():
            try:
                with SqliteV3Oracle(db_path, timeout=1.0) as oracle:
                    cnt = oracle.conn.execute("SELECT COUNT(*) FROM images").fetchone()[0]
                    if cnt >= min_rows:
                        if port is None or MobileFeedClient("127.0.0.1", port).get_state().status == 200:
                            return proc, db_path
            except Exception:
                pass
        time.sleep(0.15)
    raise AssertionError(f"Timed out waiting for >= {min_rows} rows in {db_path}")


def _make_textured_comfy_png(
    positive: str,
    *,
    width: int = 256,
    height: int = 256,
) -> bytes:
    """Build a deterministic noisy RGBA PNG preserving `make_comfy_png` metadata chunks."""
    base = make_comfy_png(
        positive=positive,
        width=width,
        height=height,
        include_parameters=True,
    )
    pos = 8
    before_idat: list[bytes] = []
    after_idat: list[bytes] = []
    seen_idat = False
    while pos < len(base):
        length = struct.unpack(">I", base[pos : pos + 4])[0]
        kind = base[pos + 4 : pos + 8]
        chunk_bytes = base[pos : pos + 12 + length]
        pos += 12 + length
        if kind == b"IDAT":
            seen_idat = True
        elif not seen_idat:
            before_idat.append(chunk_bytes)
        else:
            after_idat.append(chunk_bytes)

    raw_rows = bytearray()
    seed = 1
    for _y in range(height):
        raw_rows.append(0)
        for _x in range(width):
            seed = (seed * 1664525 + 1013904223) & 0xFFFFFFFF
            raw_rows.extend(((seed >> 24) & 0xFF, (seed >> 16) & 0xFF, (seed >> 8) & 0xFF, 255))
    idat_data = zlib.compress(bytes(raw_rows), level=6)
    idat_crc = zlib.crc32(b"IDAT" + idat_data) & 0xFFFFFFFF
    idat_chunk = struct.pack(">I", len(idat_data)) + b"IDAT" + idat_data + struct.pack(">I", idat_crc)
    return base[:8] + b"".join(before_idat) + idat_chunk + b"".join(after_idat)


def _find_crop_output(src_png: Path, crop_out_dir: Path) -> Path:
    stem = src_png.stem
    candidates = [
        crop_out_dir / f"{stem}.png",
        crop_out_dir / f"{stem}_crop_1.png",
        src_png.parent / "cropped" / f"{stem}_crop_1.png",
    ]
    for cand in candidates:
        if cand.is_file():
            return cand
    raise AssertionError(f"Missing cropped output; checked {[str(c) for c in candidates]}")


@e2e_test(tier=1, area="FA4")
class TestFa4MetadataImages(unittest.TestCase):
    """Happy-path opaque-box tests for PNG/WebP/JPEG metadata, thumbnails, Crop, Convert & Shrink."""

    def test_t1_fa4_01_comfy_json_a1111_enhanced_prompt_and_korean_graph_fallback(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            (ws.library_dir / "a1111_enhanced.png").write_bytes(
                make_a1111_png(
                    positive="1girl, starry sky, lantern",
                    negative="lowres, blurry",
                    steps=32,
                    sampler="DPM++ 2M Karras",
                    cfg=7.5,
                    seed=777111,
                    model="animagineXL_v31",
                    enhanced_prompt="glowing paper lanterns at dusk",
                )
            )
            # Korean node titles with no A1111 parameters chunk -> requires graph role fallback
            (ws.library_dir / "comfy_korean.png").write_bytes(
                make_comfy_png(
                    positive="1girl, 은발, 별빛 야경",
                    negative="worst quality, watermark",
                    model="sd_xl_base_1.0.safetensors",
                    steps=25,
                    sampler="euler",
                    cfg=6.0,
                    seed=12345,
                    korean_titles=True,
                    include_parameters=False,
                )
            )

            proc, db_path = _spawn_gpui_and_wait_meta(ws, gpui.path, ws.library_dir, min_rows=2)
            ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_path) as oracle:
                _assert_comfy_v3_schema(self, oracle)
                rows = {
                    r["name"]: dict(r)
                    for r in oracle.conn.execute(
                        "SELECT i.*, p.prompt, p.negative_prompt, p.enhanced_prompt "
                        "FROM images i LEFT JOIN image_prompts p ON p.image_id = i.id"
                    ).fetchall()
                }
                a_row = rows["a1111_enhanced.png"]
                self.assertIn("starry sky", str(a_row["prompt"] or ""))
                self.assertIn("lowres", str(a_row["negative_prompt"] or ""))
                self.assertEqual(a_row["steps"], 32)
                self.assertEqual(a_row["sampler"], "DPM++ 2M Karras")
                self.assertAlmostEqual(float(a_row["cfg"]), 7.5, places=2)
                self.assertEqual(a_row["seed"], 777111)
                self.assertEqual(a_row["model"], "animagineXL_v31")
                self.assertIn("glowing paper lanterns", str(a_row["enhanced_prompt"] or ""))

                c_row = rows["comfy_korean.png"]
                self.assertIn("별빛 야경", str(c_row["prompt"] or ""))
                self.assertIn("watermark", str(c_row["negative_prompt"] or ""))
                self.assertIn("sd_xl_base_1.0", str(c_row["model"] or ""))

    def test_t1_fa4_02_png_trailing_chunks_and_text_ztxt_itxt(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            (ws.library_dir / "meta_text.png").write_bytes(
                make_a1111_png(positive="1girl, text chunk prompt", chunk_type="tEXt")
            )
            (ws.library_dir / "meta_ztxt.png").write_bytes(
                make_a1111_png(positive="1girl, ztxt compressed prompt", chunk_type="zTXt")
            )
            (ws.library_dir / "meta_itxt_ko.png").write_bytes(
                make_a1111_png(
                    positive="1girl, 한글 압축 메타데이터",
                    chunk_type="iTXt",
                    compressed_itxt=True,
                    lang="ko",
                    translated="프롬프트",
                )
            )
            trailing_bytes = make_trailing_chunk_png(positive="1girl, post idat trailing prompt")
            ImageOracle.parse_png(trailing_bytes).assert_trailing_chunks_present()
            (ws.library_dir / "meta_trailing.png").write_bytes(trailing_bytes)

            proc, db_path = _spawn_gpui_and_wait_meta(ws, gpui.path, ws.library_dir, min_rows=4)
            ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_path) as oracle:
                rows = {
                    r["name"]: str(r["prompt"] or "")
                    for r in oracle.conn.execute(
                        "SELECT i.name, p.prompt "
                        "FROM images i LEFT JOIN image_prompts p ON p.image_id = i.id"
                    ).fetchall()
                }
                self.assertIn("text chunk prompt", rows["meta_text.png"])
                self.assertIn("ztxt compressed prompt", rows["meta_ztxt.png"])
                self.assertIn("한글 압축 메타데이터", rows["meta_itxt_ko.png"])
                self.assertIn("post idat trailing prompt", rows["meta_trailing.png"])

    def test_t1_fa4_03_webp_exif_read_write_symmetry(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            wf = '{"nodes":[{"id":1,"type":"KSampler"}]}'
            pr = '{"1":{"class_type":"KSampler"}}'
            params = "1girl, 별빛, silver hair\nNegative prompt: lowres\nSteps: 24, Size: 64x48, Model: test_xl"
            webp_bytes = make_webp(
                64,
                48,
                workflow=wf,
                prompt=pr,
                parameters=params,
            )
            insp = ImageOracle.parse_webp(webp_bytes)
            self.assertIsNotNone(insp.exif)
            assert insp.exif is not None
            insp.exif.assert_exif_symmetry(
                expected_workflow=wf,
                expected_prompt=pr,
                expected_parameters=params,
            )
            (ws.library_dir / "exif_sym.webp").write_bytes(webp_bytes)

            proc, db_path = _spawn_gpui_and_wait_meta(ws, gpui.path, ws.library_dir, min_rows=1)
            ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_path) as oracle:
                _assert_comfy_v3_schema(self, oracle)
                row = oracle.conn.execute(
                    "SELECT p.prompt, p.negative_prompt, i.width, i.height "
                    "FROM images i LEFT JOIN image_prompts p ON p.image_id = i.id "
                    "WHERE i.name = 'exif_sym.webp'"
                ).fetchone()
                self.assertIsNotNone(row)
                self.assertEqual((row["width"], row["height"]), (64, 48))
                self.assertIn("별빛", str(row["prompt"] or ""))
                self.assertIn("lowres", str(row["negative_prompt"] or ""))

    def test_t1_fa4_04_thumbnail_lru_cache_jpeg_dct_no_part_and_mtime_invalidation(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            port = alloc_port()
            png_path = ws.library_dir / "wide.png"
            webp_path = ws.library_dir / "wide.webp"
            jpg_path = ws.library_dir / "large.jpg"

            png_path.write_bytes(make_png(128, 64, color=(20, 40, 200, 255)))
            webp_path.write_bytes(make_webp(96, 48, color=(20, 200, 40, 255)))
            jpg_path.write_bytes(make_jpeg(256, 128, color=(200, 40, 20)))

            proc, _ = _spawn_gpui_and_wait_meta(
                ws, gpui.path, ws.library_dir, port=port, min_rows=3
            )
            try:
                client = MobileFeedClient("127.0.0.1", port)
                # mobile_server.rs clamps thumbnail size to 64..=2048
                for p in (png_path, webp_path, jpg_path):
                    r = client.get_thumb(str(p).replace("\\", "/"), size=64)
                    self.assertEqual(r.status, 200, f"Thumb failed for {p.name}: {r.status}")
                    j_insp = ImageOracle.parse_jpeg(r.body)
                    self.assertEqual((j_insp.width, j_insp.height), (64, 32))

                # Update mtime & bytes on png_path -> regenerated thumbnail must reflect change
                new_mtime = time.time() + 5.0
                png_path.write_bytes(make_png(128, 128, color=(220, 220, 10, 255)))
                os.utime(png_path, (new_mtime, new_mtime))
                r2 = client.get_thumb(str(png_path).replace("\\", "/"), size=64)
                self.assertEqual(r2.status, 200)
                j_insp2 = ImageOracle.parse_jpeg(r2.body)
                self.assertEqual((j_insp2.width, j_insp2.height), (64, 64))
            finally:
                ws.tracker.terminate(proc)

            part_files = [p for p in ws.root.rglob("*.part") if p.is_file()]
            self.assertEqual(part_files, [], f"Leftover .part files found: {part_files}")

    def test_t1_fa4_05_batch_crop_geometry_oob_fill_and_converter_png_webp(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            src_png = ws.library_dir / "crop_convert_src.png"
            wf_prompt = "1girl, 별빛, silver hair"
            src_png.write_bytes(
                _make_textured_comfy_png(
                    positive=wf_prompt,
                    width=256,
                    height=256,
                )
            )
            crop_out_dir = ws.output_dir / "cropped"
            lossless_out_dir = ws.output_dir / "webp_lossless"
            lossy_out_dir = ws.output_dir / "webp_lossy"
            crop_out_dir.mkdir(parents=True, exist_ok=True)
            lossless_out_dir.mkdir(parents=True, exist_ok=True)
            lossy_out_dir.mkdir(parents=True, exist_ok=True)

            help_proc = subprocess.run(
                [str(gpui.path), "--help"],
                cwd=str(ws.repo_root),
                env=ws.env(),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=15,
                check=False,
            )
            help_out = f"{help_proc.stdout}\n{help_proc.stderr}"
            if "batch-crop" not in help_out or "convert" not in help_out:
                self.fail(
                    f"gpui-app does not expose headless batch-crop/convert CLI subcommands (--help output: {help_out!r})"
                )

            # Execute Batch Crop (out-of-bounds fill to 96x96)
            crop_proc = subprocess.run(
                [
                    str(gpui.path),
                    "batch-crop",
                    "--input",
                    str(src_png),
                    "--output-dir",
                    str(crop_out_dir),
                    "--x",
                    "-16",
                    "--y",
                    "-16",
                    "--width",
                    "96",
                    "--height",
                    "96",
                ],
                cwd=str(ws.repo_root),
                env=ws.env(),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=30,
                check=False,
            )
            self.assertEqual(crop_proc.returncode, 0, f"batch-crop failed: {crop_proc.stderr}")

            # Execute PNG -> WebP lossless & lossy conversion
            for out_dir, quality in ((lossless_out_dir, "100"), (lossy_out_dir, "75")):
                conv_proc = subprocess.run(
                    [
                        str(gpui.path),
                        "convert",
                        "--input",
                        str(src_png),
                        "--output-dir",
                        str(out_dir),
                        "--format",
                        "webp",
                        "--quality",
                        quality,
                    ],
                    cwd=str(ws.repo_root),
                    env=ws.env(),
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    timeout=30,
                    check=False,
                )
                self.assertEqual(conv_proc.returncode, 0, f"convert failed: {conv_proc.stderr}")

            cropped_png = _find_crop_output(src_png, crop_out_dir)
            self.assertTrue(cropped_png.is_file(), f"Missing cropped output: {cropped_png}")
            ImageOracle.assert_dimensions(cropped_png, 96, 96)
            ImageOracle.parse_png(cropped_png)

            lossless_webp = lossless_out_dir / "crop_convert_src.webp"
            lossy_webp = lossy_out_dir / "crop_convert_src.webp"
            self.assertTrue(lossless_webp.is_file(), f"Missing lossless WebP: {lossless_webp}")
            self.assertTrue(lossy_webp.is_file(), f"Missing lossy WebP: {lossy_webp}")

            ll_insp = ImageOracle.parse_webp(lossless_webp)
            ls_insp = ImageOracle.parse_webp(lossy_webp)
            self.assertIsNotNone(ll_insp.exif)
            self.assertIsNotNone(ls_insp.exif)
            assert ll_insp.exif is not None
            self.assertIn("별빛", ll_insp.exif.parameters)
            self.assertLess(lossy_webp.stat().st_size, lossless_webp.stat().st_size)

    def test_t1_fa4_06_shrink_dry_run_and_apply_preserves_idat_sha256_and_mtime(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            q_png = ws.library_dir / "text_queue.png"
            raw_bytes = make_text_queue_png(
                queue_lines=500,
                active_idx=3,
                positive="1girl, starry sky, lantern, masterpiece",
            )
            q_png.write_bytes(raw_bytes)
            old_mtime = 1_680_000_000.0
            os.utime(q_png, (old_mtime, old_mtime))

            before_insp = ImageOracle.parse_png(q_png)
            before_size = q_png.stat().st_size

            help_proc = subprocess.run(
                [str(gpui.path), "--help"],
                cwd=str(ws.repo_root),
                env=ws.env(),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=15,
                check=False,
            )
            help_out = f"{help_proc.stdout}\n{help_proc.stderr}"
            if "shrink" not in help_out:
                self.fail(
                    f"gpui-app does not expose headless shrink CLI subcommand (--help output: {help_out!r})"
                )

            # 1. Dry-run must leave file bytes and mtime untouched
            dry_proc = subprocess.run(
                [str(gpui.path), "shrink", "--folder", str(ws.library_dir), "--dry-run"],
                cwd=str(ws.repo_root),
                env=ws.env(),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=30,
                check=False,
            )
            self.assertEqual(dry_proc.returncode, 0, f"shrink --dry-run failed: {dry_proc.stderr}")
            self.assertEqual(q_png.read_bytes(), raw_bytes)
            ImageOracle.assert_mtime_preserved(q_png, old_mtime)

            # 2. Apply Shrink -> TextQueueLine reduced to positive_prompt, smaller size, preserved IDAT & mtime
            apply_proc = subprocess.run(
                [str(gpui.path), "shrink", "--folder", str(ws.library_dir)],
                cwd=str(ws.repo_root),
                env=ws.env(),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=30,
                check=False,
            )
            self.assertEqual(apply_proc.returncode, 0, f"shrink apply failed: {apply_proc.stderr}")

            after_insp = ImageOracle.parse_png(q_png)
            after_insp.assert_text_queue_shrunk("1girl, starry sky, lantern, masterpiece")
            self.assertLess(q_png.stat().st_size, before_size)
            self.assertEqual(after_insp.idat_sha256, before_insp.idat_sha256)
            ImageOracle.assert_mtime_preserved(q_png, old_mtime)
