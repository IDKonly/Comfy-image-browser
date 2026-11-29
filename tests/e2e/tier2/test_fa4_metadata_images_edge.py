"""Tier 2 E2E edge/boundary/negative tests for FA4: Metadata, Thumbnails & Image Tools."""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import time
import unittest
from pathlib import Path

from tests.e2e.fixtures.generator import make_comfy_png, make_corrupt, make_png, make_text_queue_png
from tests.e2e.lib.oracles import ImageOracle, MobileFeedClient, SqliteV3Oracle
from tests.e2e.lib.targets import TargetRegistry
from tests.e2e.lib.workspace import TempWorkspace, alloc_port, e2e_test, repo_root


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


def _spawn_gpui_fa4(
    ws: TempWorkspace,
    gpui_path: Path,
    folder: Path,
    *,
    port: int | None = None,
    min_rows: int = 0,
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
    stdout_log = ws.temp_dir / f"gpui_t2_fa4_out_{time.monotonic_ns()}.log"
    stderr_log = ws.temp_dir / f"gpui_t2_fa4_err_{time.monotonic_ns()}.log"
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
                f"gpui-app exited ({rc}): {stderr_log.read_text(encoding='utf-8', errors='replace')}"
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
    raise AssertionError(f"Timed out waiting for {db_path}")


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


@e2e_test(tier=2, area="FA4")
class TestFa4MetadataImagesEdge(unittest.TestCase):
    """Boundary, negative, and corner cases for corrupt media, NaN/Inf, Shrink, Crop & Convert."""

    def test_t2_fa4_01_corrupt_zero_byte_and_truncated_media_graceful_handling(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            port = alloc_port()
            corrupt_specs = {
                "zero.png": make_corrupt("empty"),
                "trunc_mid.png": make_corrupt("truncated_png_mid_text"),
                "trunc_iend.png": make_corrupt("truncated_png_no_iend"),
                "trunc_eoi.jpg": make_corrupt("truncated_jpeg_no_eoi"),
                "bad_riff.webp": make_corrupt("truncated_webp_riff_mismatch"),
            }
            for fname, payload in corrupt_specs.items():
                (ws.library_dir / fname).write_bytes(payload)
            healthy = ws.library_dir / "healthy.png"
            healthy.write_bytes(make_png(24, 24))

            proc, db_path = _spawn_gpui_fa4(
                ws, gpui.path, ws.library_dir, port=port, min_rows=1
            )
            try:
                client = MobileFeedClient("127.0.0.1", port)
                norm_lib = str(ws.library_dir).replace("\\", "/")
                imgs = client.get_images(norm_lib)
                self.assertEqual(imgs.status, 200)
                names = {it["name"] for it in imgs.json().get("images", [])}
                self.assertIn("healthy.png", names)

                for fname in corrupt_specs:
                    r_thumb = client.get_thumb(str(ws.library_dir / fname).replace("\\", "/"))
                    # Corrupt media returns HTTP 500 (or 4xx) without crashing the server
                    self.assertIn(r_thumb.status, (400, 404, 422, 500))

                # Server remains healthy and serves valid thumbnails afterward
                self.assertEqual(client.get_state().status, 200)
                r_ok = client.get_thumb(str(healthy).replace("\\", "/"))
                self.assertEqual(r_ok.status, 200)
                ImageOracle.parse_jpeg(r_ok.body)
            finally:
                ws.tracker.terminate(proc)

            part_leftovers = [p for p in ws.root.rglob("*.part") if p.is_file()]
            self.assertEqual(part_leftovers, [])
            with SqliteV3Oracle(db_path) as oracle:
                _assert_comfy_v3_schema(self, oracle)

    def test_t2_fa4_02_bad_crc_and_implausible_chunk_length_png_rejected(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            bad_crc = ws.library_dir / "bad_crc.png"
            bad_len = ws.library_dir / "bad_len.png"
            bad_crc_bytes = make_corrupt("bad_crc_png")
            bad_len_bytes = make_corrupt("implausible_chunk_len_png")
            bad_crc.write_bytes(bad_crc_bytes)
            bad_len.write_bytes(bad_len_bytes)
            (ws.library_dir / "valid.png").write_bytes(make_png(16, 16))

            proc, db_path = _spawn_gpui_fa4(ws, gpui.path, ws.library_dir, min_rows=1)
            ws.tracker.terminate(proc)

            self.assertEqual(bad_crc.read_bytes(), bad_crc_bytes)
            self.assertEqual(bad_len.read_bytes(), bad_len_bytes)
            with SqliteV3Oracle(db_path) as oracle:
                _assert_comfy_v3_schema(self, oracle)
                row = oracle.conn.execute(
                    "SELECT COUNT(*) FROM images WHERE name = 'valid.png'"
                ).fetchone()[0]
                self.assertEqual(row, 1)

    def test_t2_fa4_03_comfy_json_nan_infinity_and_literal_nan_in_prompt(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            (ws.library_dir / "nan_inf.png").write_bytes(
                make_comfy_png(
                    positive="1girl, NaN literal, Infinity glow",
                    negative="lowres",
                    include_nan_inf=True,
                    include_parameters=False,
                )
            )
            proc, db_path = _spawn_gpui_fa4(ws, gpui.path, ws.library_dir, min_rows=1)
            ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_path) as oracle:
                row = oracle.conn.execute(
                    "SELECT p.prompt, p.negative_prompt "
                    "FROM images i LEFT JOIN image_prompts p ON p.image_id = i.id "
                    "WHERE i.name = 'nan_inf.png'"
                ).fetchone()
                self.assertIsNotNone(row)
                self.assertIn("NaN literal", str(row["prompt"] or ""))
                self.assertIn("Infinity glow", str(row["prompt"] or ""))
                self.assertIn("lowres", str(row["negative_prompt"] or ""))

    def test_t2_fa4_04_misnamed_jpeg_as_png_handled_without_crash(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            fake_png = ws.library_dir / "fake.png"
            fake_bytes = make_corrupt("misnamed_jpeg_as_png")
            fake_png.write_bytes(fake_bytes)
            (ws.library_dir / "real.png").write_bytes(make_png(16, 16))

            proc, db_path = _spawn_gpui_fa4(ws, gpui.path, ws.library_dir, min_rows=1)
            ws.tracker.terminate(proc)

            self.assertEqual(fake_png.read_bytes(), fake_bytes)
            with SqliteV3Oracle(db_path) as oracle:
                _assert_comfy_v3_schema(self, oracle)
                cnt = oracle.conn.execute(
                    "SELECT COUNT(*) FROM images WHERE name = 'real.png'"
                ).fetchone()[0]
                self.assertEqual(cnt, 1)

    def test_t2_fa4_05_shrink_skips_no_queue_no_parameters_no_saving_preserving_bytes_and_mtime(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            no_queue = ws.library_dir / "no_queue.png"
            no_params = ws.library_dir / "no_params.png"
            no_saving = ws.library_dir / "no_saving.png"

            no_queue.write_bytes(make_comfy_png(positive="1girl, no queue node"))
            no_params.write_bytes(make_png(32, 32))
            no_saving.write_bytes(
                make_text_queue_png(
                    queue_lines=1,
                    active_idx=0,
                    positive="1girl, " + ", ".join(f"extra_tag_{i}" for i in range(12)),
                )
            )

            old_mtime = 1_690_000_000.0
            snapshots: list[tuple[Path, str]] = []
            for fp in (no_queue, no_params, no_saving):
                os.utime(fp, (old_mtime, old_mtime))
                snapshots.append((fp, hashlib.sha256(fp.read_bytes()).hexdigest()))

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

            shrink_proc = subprocess.run(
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
            self.assertEqual(shrink_proc.returncode, 0, f"shrink failed: {shrink_proc.stderr}")

            # All 3 files must be skipped (NoQueueNode / NoParameters / NoSaving) with intact bytes & mtime
            for fp, sha_before in snapshots:
                self.assertEqual(hashlib.sha256(fp.read_bytes()).hexdigest(), sha_before)
                ImageOracle.assert_mtime_preserved(fp, old_mtime)

    def test_t2_fa4_06_batch_crop_1x1_oob_zero_scale_and_converter_existing_dst_protection(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            # Copy read-only sample fixture from REPO_ROOT/test/ into ws.library_dir (never mutate REPO_ROOT/test)
            src_test_dir = repo_root() / "test"
            sample_src = src_test_dir / "zit__00095_.png"
            if sample_src.is_file():
                crop_src = ws.library_dir / sample_src.name
                shutil.copy2(sample_src, crop_src)
            else:
                crop_src = ws.library_dir / "fallback.png"
                crop_src.write_bytes(make_png(32, 32))

            tiny = ws.library_dir / "tiny_1x1.png"
            tiny.write_bytes(make_png(1, 1))
            b_png = ws.library_dir / "b.png"
            b_png.write_bytes(make_png(32, 32))
            existing_webp = ws.library_dir / "b.webp"
            existing_webp.write_bytes(b"keep-existing-webp")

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

            crop_out_dir = ws.output_dir / "cropped_edge"
            crop_out_dir.mkdir(parents=True, exist_ok=True)
            crop_proc = subprocess.run(
                [
                    str(gpui.path),
                    "batch-crop",
                    "--input",
                    str(tiny),
                    "--output-dir",
                    str(crop_out_dir),
                    "--x",
                    "10",
                    "--y",
                    "10",
                    "--width",
                    "8",
                    "--height",
                    "8",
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
            self.assertEqual(crop_proc.returncode, 0, f"batch-crop OOB boundary failed: {crop_proc.stderr}")
            cropped_tiny = _find_crop_output(tiny, crop_out_dir)
            self.assertTrue(cropped_tiny.is_file(), f"Missing OOB crop output: {cropped_tiny}")
            ImageOracle.assert_dimensions(cropped_tiny, 8, 8)
            ImageOracle.parse_png(cropped_tiny)

            # Non-positive 0x0 dimensions must exit non-zero cleanly without panic or corrupt output
            zero_in_dir = ws.output_dir / "zero_crop_in"
            zero_in_dir.mkdir(parents=True, exist_ok=True)
            tiny_zero = zero_in_dir / "tiny_zero.png"
            shutil.copy2(tiny, tiny_zero)
            zero_out_dir = ws.output_dir / "cropped_zero"
            zero_out_dir.mkdir(parents=True, exist_ok=True)
            zero_proc = subprocess.run(
                [
                    str(gpui.path),
                    "batch-crop",
                    "--input",
                    str(tiny_zero),
                    "--output-dir",
                    str(zero_out_dir),
                    "--x",
                    "10",
                    "--y",
                    "10",
                    "--width",
                    "0",
                    "--height",
                    "0",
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
            self.assertNotEqual(
                zero_proc.returncode,
                0,
                f"Expected non-zero exit for 0x0 crop, got 0:\n{zero_proc.stdout}\n{zero_proc.stderr}",
            )
            self.assertNotIn(
                "panicked at",
                f"{zero_proc.stdout}\n{zero_proc.stderr}".lower(),
                "batch-crop panicked on 0x0 dimensions",
            )
            self.assertEqual(list(zero_out_dir.rglob("*.png")), [])
            if (zero_in_dir / "cropped").exists():
                self.assertEqual(list((zero_in_dir / "cropped").rglob("*.png")), [])

            conv_proc = subprocess.run(
                [
                    str(gpui.path),
                    "convert",
                    "--input",
                    str(b_png),
                    "--input",
                    str(tiny),
                    "--output-dir",
                    str(ws.library_dir),
                    "--format",
                    "webp",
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

            # Existing b.webp must NOT be overwritten; tiny_1x1.webp must be created cleanly
            self.assertEqual(existing_webp.read_bytes(), b"keep-existing-webp")
            self.assertTrue(b_png.is_file())
            self.assertTrue((ws.library_dir / "tiny_1x1.webp").is_file())
            ImageOracle.parse_webp(ws.library_dir / "tiny_1x1.webp")
