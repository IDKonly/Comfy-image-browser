"""Self-tests for the ComfyView E2E harness, fixtures, workspace, targets, and oracles.

Uses 100% Python 3.12 stdlib for the harness itself, and cross-verifies synthetic
images against PIL.Image when PIL is present in the Python environment.
"""

from __future__ import annotations

import contextlib
import http.server
import importlib
import io
import json
import os
import sqlite3
import struct
import subprocess
import sys
import threading
import time
import unittest
import zlib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tests.e2e.fixtures.generator import (  # noqa: E402
    create_unicode_fixtures,
    generate_corpus_10k,
    make_a1111_png,
    make_comfy_png,
    make_corrupt,
    make_jpeg,
    make_png,
    make_text_queue_png,
    make_trailing_chunk_png,
    make_webp,
)
from tests.e2e.fixtures.sample_prompts import (  # noqa: E402
    RECOMBINE_INPUTS,
    TAXONOMY_PRESETS,
    UNICODE_PROMPTS,
    WORKSHOP_RULES,
)
from tests.e2e.lib.oracles import (  # noqa: E402
    ImageFormatError,
    ImageOracle,
    JsonRpcClient,
    JsonRpcError,
    MobileFeedClient,
    OracleError,
    SettingsOracle,
    SqliteV3Oracle,
    wait_for_gpui_ready,
)
from tests.e2e.lib.process_utils import (  # noqa: E402
    IS_WINDOWS,
    Win32JobObject,
    ZombieProcessError,
    is_pid_alive,
    wait_for_exit,
)
from tests.e2e.lib.targets import (  # noqa: E402
    TargetConfigError,
    TargetNotReadyError,
    TargetRegistry,
    _exe_name,
)
from tests.e2e.lib.workspace import (  # noqa: E402
    TempWorkspace,
    alloc_ports,
    cargo_target_dir,
    e2e_test,
    get_test_metadata,
)

try:
    from PIL import Image as PILImage  # type: ignore[import-not-found]
except ImportError:  # pragma: no cover
    PILImage = None


class TestFixtureGeneratorAndImageOracle(unittest.TestCase):
    def test_png_variants_and_pil_cross_verify(self) -> None:
        raw_png = make_png(37, 29, color=(12, 34, 56, 200))
        parsed = ImageOracle.parse_png(raw_png)
        self.assertEqual((parsed.width, parsed.height), (37, 29))
        self.assertEqual(parsed.chunk_kinds, ["IHDR", "IDAT", "IEND"])

        if PILImage is not None:
            im = PILImage.open(io.BytesIO(raw_png))
            px = im.load()
            self.assertEqual(im.size, (37, 29))
            self.assertEqual(px[0, 0], (12, 34, 56, 200))
            self.assertEqual(px[36, 28], (12, 34, 56, 200))

        # A1111 tEXt, zTXt, compressed iTXt with lang/translated, enhanced_prompt
        a1111_ztxt = make_a1111_png(
            positive="1girl, starry sky",
            enhanced_prompt="moonlit lantern glow",
            chunk_type="zTXt",
            width=32,
            height=48,
        )
        p_ztxt = ImageOracle.parse_png(a1111_ztxt)
        self.assertIn("parameters", p_ztxt.text_map)
        self.assertIn("moonlit lantern glow", p_ztxt.text_map["parameters"])
        self.assertTrue(p_ztxt.text_chunks[0].compressed)

        a1111_itxt = make_a1111_png(
            positive=UNICODE_PROMPTS[0],
            chunk_type="iTXt",
            compressed_itxt=True,
            lang="ko",
            translated="프롬프트",
        )
        p_itxt = ImageOracle.parse_png(a1111_itxt)
        self.assertIn("별빛 밤하늘", p_itxt.text_map["parameters"])
        self.assertEqual(p_itxt.text_chunks[0].language, "ko")
        self.assertEqual(p_itxt.text_chunks[0].translated, "프롬프트")
        self.assertTrue(p_itxt.text_chunks[0].compressed)

        # ComfyUI PNG with NaN/Infinity and Korean node titles
        comfy_nan = make_comfy_png(
            positive="1girl, silver hair",
            include_nan_inf=True,
            korean_titles=True,
        )
        p_comfy = ImageOracle.parse_png(comfy_nan)
        self.assertIn("prompt", p_comfy.text_map)
        self.assertIn("NaN", p_comfy.text_map["prompt"])
        self.assertIn("긍정 프롬프트", p_comfy.text_map["workflow"])

        # Trailing post-IDAT chunks
        trailing = make_trailing_chunk_png(positive="1girl, post-idat metadata")
        p_trail = ImageOracle.parse_png(trailing)
        p_trail.assert_trailing_chunks_present()
        self.assertIn("post-idat metadata", p_trail.text_map["parameters"])

    def test_text_queue_png_matches_shrink_schema(self) -> None:
        raw = make_text_queue_png(
            queue_lines=50,
            active_idx=4,
            positive="1girl, cobalt dress, lantern",
        )
        parsed = ImageOracle.parse_png(raw)
        self.assertIn("parameters", parsed.text_map)
        self.assertIn("prompt", parsed.text_map)
        self.assertIn("workflow", parsed.text_map)

        prompt_obj = json.loads(parsed.text_map["prompt"])
        wf_obj = json.loads(parsed.text_map["workflow"])
        self.assertEqual(prompt_obj["94"]["class_type"], "TextQueueLine")
        self.assertEqual(prompt_obj["94"]["inputs"]["index"], 4)
        self.assertIn("queue line 49", prompt_obj["94"]["inputs"]["text"])
        self.assertEqual(wf_obj["nodes"][0]["type"], "TextQueueLine")
        self.assertEqual(wf_obj["nodes"][0]["widgets_values"][2], 4)

        with self.assertRaises(ImageFormatError):
            parsed.assert_text_queue_shrunk("1girl, cobalt dress, lantern")

    def test_webp_vp8l_and_exif_cross_verify(self) -> None:
        wf = '{"nodes":[{"id":1,"type":"KSampler"}]}'
        pr = '{"1":{"class_type":"KSampler"}}'
        params = "1girl, 별빛, silver hair\nNegative prompt: lowres\nSteps: 20, Size: 53x41"
        webp_bytes = make_webp(
            53,
            41,
            color=(25, 140, 210, 180),
            workflow=wf,
            prompt=pr,
            parameters=params,
        )
        insp = ImageOracle.parse_webp(webp_bytes)
        self.assertEqual((insp.width, insp.height), (53, 41))
        self.assertTrue(insp.has_vp8x)
        self.assertTrue(insp.has_vp8l)
        self.assertIsNotNone(insp.exif)
        assert insp.exif is not None
        insp.exif.assert_exif_symmetry(
            expected_workflow=wf,
            expected_prompt=pr,
            expected_parameters=params,
        )

        if PILImage is not None:
            im = PILImage.open(io.BytesIO(webp_bytes))
            px = im.load()
            self.assertEqual(im.size, (53, 41))
            self.assertEqual(px[0, 0][:4], (25, 140, 210, 180))
            self.assertEqual(px[52, 40][:4], (25, 140, 210, 180))
            exif = im.getexif()
            self.assertEqual(exif.get(0x010E), wf)
            self.assertEqual(exif.get(0x010F), pr)
            self.assertEqual(exif.get(0x0131), "ComfyUI")
            exif_ifd = exif.get_ifd(0x8769)
            self.assertIn(0x9286, exif_ifd)

    def test_jpeg_sof0_and_exif_cross_verify(self) -> None:
        wf = '{"nodes":[]}'
        pr = '{"1":{"inputs":{}}}'
        params = "1boy, knight, sunset\nSteps: 25, Size: 45x33"
        jpg_bytes = make_jpeg(
            45,
            33,
            color=(200, 80, 40),
            workflow=wf,
            prompt=pr,
            parameters=params,
        )
        insp = ImageOracle.parse_jpeg(jpg_bytes)
        self.assertEqual((insp.width, insp.height), (45, 33))
        self.assertIsNotNone(insp.exif)
        assert insp.exif is not None
        insp.exif.assert_exif_symmetry(
            expected_workflow=wf,
            expected_prompt=pr,
            expected_parameters=params,
        )

        if PILImage is not None:
            im = PILImage.open(io.BytesIO(jpg_bytes))
            px = im.load()
            self.assertEqual(im.size, (45, 33))
            r, g, b = px[0, 0]
            self.assertLess(abs(r - 200), 10)
            self.assertLess(abs(g - 80), 10)
            self.assertLess(abs(b - 40), 10)
            exif = im.getexif()
            self.assertEqual(exif.get(0x010E), wf)
            self.assertEqual(exif.get(0x010F), pr)
            exif_ifd = exif.get_ifd(0x8769)
            self.assertIn(0x9286, exif_ifd)

    def test_corrupt_fixtures_rejected(self) -> None:
        png_corrupts = (
            "empty",
            "truncated_png_mid_text",
            "truncated_png_no_iend",
            "bad_crc_png",
            "implausible_chunk_len_png",
            "misnamed_jpeg_as_png",
        )
        for kind in png_corrupts:
            with self.subTest(kind=kind):
                with self.assertRaises(ImageFormatError):
                    ImageOracle.parse_png(make_corrupt(kind))

        with self.assertRaises(ImageFormatError):
            ImageOracle.parse_jpeg(make_corrupt("truncated_jpeg_no_eoi"))

        with self.assertRaises(ImageFormatError):
            ImageOracle.parse_webp(make_corrupt("truncated_webp_riff_mismatch"))

    def test_image_oracle_rejects_missing_png_idat_and_truncated_webp_payload(self) -> None:
        def _png_chunk(kind: bytes, data: bytes) -> bytes:
            crc = zlib.crc32(kind + data) & 0xFFFFFFFF
            return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", crc)

        no_idat_png = (
            b"\x89PNG\r\n\x1a\n"
            + _png_chunk(b"IHDR", struct.pack(">IIBBBBB", 4, 4, 8, 6, 0, 0, 0))
            + _png_chunk(b"IEND", b"")
        )
        with self.assertRaises(ImageFormatError):
            ImageOracle.parse_png(no_idat_png)

        # RIFF declares riff_size=16 (end_limit=24), but inner VP8X size=16 overflows end_limit
        # even though trailing bytes keep len(buf) >= data_end.
        bad_webp = (
            b"RIFF"
            + struct.pack("<I", 16)
            + b"WEBP"
            + b"VP8X"
            + struct.pack("<I", 16)
            + (b"\x00" * 24)
        )
        with self.assertRaises(ImageFormatError):
            ImageOracle.parse_webp(bad_webp)

    def test_real_repo_test_fixtures_read_only(self) -> None:
        test_dir = REPO_ROOT / "test"
        self.assertTrue(test_dir.is_dir(), f"Missing repo test/ dir at {test_dir}")

        dup_png = test_dir / "2026-02-06_165524_00003.png"
        if dup_png.is_file():
            insp = ImageOracle.parse_png(dup_png)
            self.assertGreater(insp.width, 0)
            self.assertGreater(insp.height, 0)
            self.assertGreater(len(insp.text_chunks), 3)
            self.assertIn("parameters", insp.text_map)

        zit_png = test_dir / "zit__00095_.png"
        if zit_png.is_file():
            insp = ImageOracle.parse_png(zit_png)
            self.assertIn("prompt", insp.text_map)
            self.assertIn("workflow", insp.text_map)

        real_jpg = test_dir / "9c31f0e4b46475d42d7012a7a7e975e8af6a968f68aedbbc9a809059f51425ac.jpg"
        if real_jpg.is_file():
            j_insp = ImageOracle.parse_jpeg(real_jpg)
            self.assertGreater(j_insp.width, 0)
            self.assertGreater(j_insp.height, 0)
            self.assertIsNotNone(j_insp.exif_bytes)


class TestWorkspaceAndProcessUtils(unittest.TestCase):
    def test_workspace_isolation_unicode_and_cleanup(self) -> None:
        ports = alloc_ports(3)
        self.assertEqual(len(ports), 3)
        self.assertEqual(len(set(ports)), 3)

        ws_root: Path
        with TempWorkspace() as ws:
            ws_root = ws.root
            for sub in (
                ws.app_data_dir,
                ws.library_dir,
                ws.nas_root_dir,
                ws.output_dir,
                ws.temp_dir,
            ):
                self.assertTrue(sub.is_dir())

            env = ws.env()
            self.assertEqual(env["APPDATA"], str(ws.app_data_dir))
            self.assertEqual(env["TMP"], str(ws.temp_dir))
            self.assertEqual(env["TEMP"], str(ws.temp_dir))
            self.assertEqual(env["PYTHONUTF8"], "1")
            self.assertNotIn("VITEST", ws.env(inherit=False))
            if "VITEST" not in os.environ:
                self.assertNotIn("VITEST", env)
            self.assertEqual(ws.env(extra={"VITEST": "1"})["VITEST"], "1")
            self.assertTrue(Path(env["CARGO_TARGET_DIR"]).is_absolute())

            old_target_override = os.environ.pop("COMFYVIEW_E2E_CARGO_TARGET_DIR", None)
            old_sccache_port = os.environ.pop("SCCACHE_SERVER_PORT", None)
            try:
                self.assertEqual(
                    cargo_target_dir(REPO_ROOT),
                    (REPO_ROOT / "target_test_e2e").resolve(),
                )
                c_env = ws.cargo_env()
                self.assertEqual(c_env["SCCACHE_SERVER_PORT"], "4231")
                self.assertEqual(c_env["COMFYVIEW_APP_DATA_DIR"], str(ws.app_data_dir))
                expected_cargo_tmp = (ws.repo_root / "target_test_e2e" / ".tmp").resolve()
                self.assertTrue(expected_cargo_tmp.is_dir())
                self.assertEqual(Path(c_env["TMP"]).resolve(), expected_cargo_tmp)
                self.assertEqual(Path(c_env["TEMP"]).resolve(), expected_cargo_tmp)
                self.assertEqual(Path(c_env["TMPDIR"]).resolve(), expected_cargo_tmp)
                self.assertEqual(
                    Path(c_env["CARGO_TARGET_DIR"]).resolve(),
                    (ws.repo_root / "target_test_e2e").resolve(),
                )
                for host_key in (
                    "APPDATA",
                    "LOCALAPPDATA",
                    "USERPROFILE",
                    "HOME",
                    "RUSTUP_HOME",
                    "CARGO_HOME",
                    "SCCACHE_DIR",
                ):
                    host_val = os.environ.get(host_key, "").strip()
                    if host_val:
                        self.assertEqual(c_env.get(host_key), host_val)
                if (Path.home() / ".rustup").is_dir():
                    self.assertIn("RUSTUP_HOME", c_env)
                if (Path.home() / ".cargo").is_dir():
                    self.assertIn("CARGO_HOME", c_env)
            finally:
                if old_target_override is not None:
                    os.environ["COMFYVIEW_E2E_CARGO_TARGET_DIR"] = old_target_override
                if old_sccache_port is not None:
                    os.environ["SCCACHE_SERVER_PORT"] = old_sccache_port

            created = create_unicode_fixtures(ws.unicode_dir())
            self.assertEqual(len(created), 4)
            for p in created:
                self.assertTrue(p.is_file())

        self.assertFalse(ws_root.exists())

    def test_process_tracker_and_job_object_zero_zombies(self) -> None:
        # Spawn a parent python process that spawns a long-lived sleeping grandchild,
        # then verify Job Object / tracker teardown kills BOTH with zero zombies.
        with TempWorkspace() as ws:
            pid_file = ws.temp_dir / "grandchild.pid"
            child_code = (
                "import subprocess, sys, time, pathlib; "
                f"p = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)']); "
                f"pathlib.Path({str(pid_file)!r}).write_text(str(p.pid), encoding='utf-8'); "
                "time.sleep(60)"
            )
            proc = ws.spawn([sys.executable, "-c", child_code])
            deadline = time.monotonic() + 5.0
            while not pid_file.exists() and time.monotonic() < deadline:
                time.sleep(0.05)
            self.assertTrue(pid_file.exists(), "Grandchild PID file not written")
            grandchild_pid = int(pid_file.read_text(encoding="utf-8").strip())
            ws.tracker.track_pid(grandchild_pid)
            self.assertTrue(is_pid_alive(proc.pid))
            self.assertTrue(is_pid_alive(grandchild_pid))

        self.assertTrue(wait_for_exit(proc.pid, timeout=3.0))
        self.assertTrue(wait_for_exit(grandchild_pid, timeout=3.0))
        self.assertFalse(is_pid_alive(proc.pid))
        self.assertFalse(is_pid_alive(grandchild_pid))

    @unittest.skipUnless(IS_WINDOWS, "Win32 Job Object only on Windows")
    def test_win32_job_object_direct_query(self) -> None:
        with Win32JobObject(kill_on_close=True) as job:
            proc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
            job.assign_process(proc)
            pids = job.query_pids()
            self.assertIn(proc.pid, pids)
        rc = proc.wait(timeout=3.0)
        self.assertIsNotNone(rc)
        self.assertFalse(is_pid_alive(proc.pid))

    def test_generate_corpus_10k_performance_and_structure(self) -> None:
        with TempWorkspace() as ws:
            t0 = time.perf_counter()
            stats = generate_corpus_10k(ws.library_dir, count=10_000, subdirs=10, batch_size=5)
            elapsed = time.perf_counter() - t0
            self.assertEqual(stats.count, 10_000)
            self.assertLess(
                elapsed,
                12.0,
                f"10k corpus generation took {elapsed:.2f}s (expected < 12.0s)",
            )
            sample_file = ws.library_dir / "set_00" / "img_00000.png"
            self.assertTrue(sample_file.is_file())
            insp = ImageOracle.parse_png(sample_file)
            self.assertEqual((insp.width, insp.height), (16, 16))
            self.assertIn("batch_0000", insp.text_map["parameters"])
            self.assertTrue((ws.library_dir / "한글_세트").is_dir())

    def test_temp_workspace_cleanup_preserves_zombie_error_over_rmtree_oserror(self) -> None:
        import tests.e2e.lib.workspace as ws_mod

        ws = TempWorkspace()
        orig_rmtree = ws_mod.rmtree_with_retry
        orig_assert_no_zombies = ws.tracker.assert_no_zombies

        def _raise_zombie(*args: object, **kwargs: object) -> None:
            raise ZombieProcessError("simulated zombie process")

        def _raise_oserror(path: Path, **kwargs: object) -> None:
            raise OSError("simulated locked file")

        ws.tracker.assert_no_zombies = _raise_zombie  # type: ignore[method-assign]
        ws_mod.rmtree_with_retry = _raise_oserror  # type: ignore[assignment]
        try:
            with self.assertRaises(ZombieProcessError):
                ws.cleanup()
        finally:
            ws.tracker.assert_no_zombies = orig_assert_no_zombies  # type: ignore[method-assign]
            ws_mod.rmtree_with_retry = orig_rmtree  # type: ignore[assignment]
            orig_rmtree(ws.root)


class TestOracles(unittest.TestCase):
    @staticmethod
    def _v3_ddl(*, folder_nocase_index: bool = True) -> str:
        folder_idx = (
            "CREATE INDEX idx_images_folder_mtime ON images (folder COLLATE NOCASE, mtime DESC);\n"
            "CREATE INDEX idx_images_folder_name  ON images (folder COLLATE NOCASE, name COLLATE NOCASE);\n"
            if folder_nocase_index
            else ""
        )
        return (
            "CREATE TABLE images (\n"
            "    id INTEGER PRIMARY KEY AUTOINCREMENT,\n"
            "    path TEXT NOT NULL UNIQUE COLLATE NOCASE,\n"
            "    name TEXT NOT NULL COLLATE NOCASE,\n"
            "    folder TEXT NOT NULL COLLATE NOCASE,\n"
            "    mtime INTEGER NOT NULL DEFAULT 0,\n"
            "    size INTEGER NOT NULL DEFAULT 0,\n"
            "    width INTEGER NOT NULL DEFAULT 0,\n"
            "    height INTEGER NOT NULL DEFAULT 0,\n"
            "    batch_key INTEGER NOT NULL DEFAULT 0,\n"
            "    model TEXT COLLATE NOCASE,\n"
            "    sampler TEXT COLLATE NOCASE,\n"
            "    steps INTEGER,\n"
            "    cfg REAL,\n"
            "    seed INTEGER,\n"
            "    has_metadata INTEGER NOT NULL DEFAULT 0,\n"
            "    has_enhanced INTEGER NOT NULL DEFAULT 0,\n"
            "    is_nsfw INTEGER NOT NULL DEFAULT 0,\n"
            "    prompt_summary TEXT,\n"
            "    negative_summary TEXT\n"
            ");\n"
            f"{folder_idx}"
            "CREATE INDEX idx_images_mtime ON images (mtime DESC);\n"
            "CREATE TABLE image_prompts (\n"
            "    image_id INTEGER PRIMARY KEY REFERENCES images(id) ON DELETE CASCADE,\n"
            "    prompt TEXT,\n"
            "    negative_prompt TEXT,\n"
            "    enhanced_prompt TEXT\n"
            ");\n"
            "CREATE TABLE image_raw (\n"
            "    image_id INTEGER PRIMARY KEY REFERENCES images(id) ON DELETE CASCADE,\n"
            "    raw_metadata TEXT NOT NULL\n"
            ");\n"
            "CREATE TABLE image_tags (\n"
            "    image_id INTEGER NOT NULL REFERENCES images(id) ON DELETE CASCADE,\n"
            "    tag TEXT NOT NULL COLLATE NOCASE,\n"
            "    PRIMARY KEY (image_id, tag)\n"
            ") WITHOUT ROWID;\n"
            "CREATE INDEX idx_image_tags_tag ON image_tags (tag COLLATE NOCASE, image_id);\n"
            "CREATE TABLE tag_counts (\n"
            "    tag TEXT PRIMARY KEY COLLATE NOCASE,\n"
            "    count INTEGER NOT NULL DEFAULT 0\n"
            ");\n"
            "CREATE VIRTUAL TABLE image_fts USING fts5(\n"
            "    name,\n"
            "    prompt,\n"
            "    negative_prompt,\n"
            "    tokenize = 'trigram case_sensitive 0'\n"
            ");\n"
        )

    def test_sqlite_v3_oracle(self) -> None:
        with TempWorkspace() as ws:
            db_path = ws.app_data_dir / ".image_manager_v3.db"
            conn = sqlite3.connect(str(db_path))
            conn.execute("PRAGMA journal_mode=WAL")
            conn.execute("PRAGMA foreign_keys=ON")
            conn.executescript(
                self._v3_ddl()
                + """
                INSERT INTO images (
                    path, name, folder, mtime, size, width, height, batch_key,
                    model, sampler, steps, cfg, seed,
                    has_metadata, has_enhanced, is_nsfw, prompt_summary, negative_summary
                )
                VALUES
                    ('C:/lib/a.png', 'a.png', 'C:/lib', 1000, 123, 512, 768, 101, 'xl', 'euler', 20, 7.0, 1, 1, 0, 0, '1girl, starry sky', 'lowres'),
                    ('C:/lib/b.png', 'b.png', 'C:/lib', 1001, 124, 512, 768, 101, 'xl', 'euler', 20, 7.0, 2, 1, 0, 0, '1girl, starry sky', 'lowres'),
                    ('C:/lib/c.png', 'c.png', 'C:/lib', 1002, 125, 512, 768, 0, NULL, NULL, NULL, NULL, NULL, 0, 0, 0, NULL, NULL);
                INSERT INTO image_prompts (image_id, prompt, negative_prompt, enhanced_prompt)
                VALUES
                    (1, '1girl, starry sky', 'lowres', NULL),
                    (2, '1girl, starry sky', 'lowres', NULL);
                INSERT INTO image_raw (image_id, raw_metadata) VALUES (1, '{}'), (2, '{}');
                INSERT INTO image_tags (image_id, tag) VALUES (1, '1girl'), (2, 'starry sky');
                INSERT INTO tag_counts (tag, count) VALUES ('1girl', 1), ('starry sky', 1);
                INSERT INTO image_fts (rowid, name, prompt, negative_prompt)
                VALUES
                    (1, 'a.png', '1girl, starry sky', 'lowres'),
                    (2, 'b.png', '1girl, starry sky', 'lowres'),
                    (3, 'c.png', '', '');
                """
            )
            conn.commit()
            conn.close()

            with SqliteV3Oracle(db_path) as oracle:
                oracle.assert_v3_schema()
                oracle.assert_normalized_paths()
                oracle.assert_batch_keys()
                oracle.assert_no_orphans()
                hits = oracle.query_fts("starry")
                self.assertEqual(len(hits), 2)
                self.assertEqual({h["prompt"] for h in hits}, {"1girl, starry sky"})

    def test_settings_oracle(self) -> None:
        with TempWorkspace() as ws:
            s_path = ws.app_data_dir / "settings.json"
            s_path.write_text(
                json.dumps(
                    {
                        "recentFolders": ["C:/art"],
                        "workshopFilter": WORKSHOP_RULES,
                        "tagTaxonomy": TAXONOMY_PRESETS,
                        "recombiner": RECOMBINE_INPUTS,
                        "mobilePassword": "",
                    }
                ),
                encoding="utf-8",
            )
            oracle = SettingsOracle(ws.app_data_dir)
            oracle.assert_no_temp_artifacts()
            oracle.assert_no_plaintext_secrets()
            oracle.assert_has_keys("recentFolders", "workshopFilter")

            # Verify plaintext secret detection
            s_path.write_text(json.dumps({"mobilePassword": "hunter2"}), encoding="utf-8")
            bad = SettingsOracle(s_path)
            with self.assertRaises(OracleError):
                bad.assert_no_plaintext_secrets()

    def test_mobile_feed_client_and_sse_stream(self) -> None:
        seen_hosts: list[str] = []
        seen_origins: list[str | None] = []

        class MockHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: object) -> None:
                return

            def do_POST(self) -> None:
                seen_hosts.append(self.headers.get("Host", ""))
                seen_origins.append(self.headers.get("Origin"))
                length = int(self.headers.get("Content-Length", "0"))
                _ = self.rfile.read(length)
                if self.path == "/login":
                    self.send_response(303)
                    self.send_header("Location", "/")
                    self.send_header(
                        "Set-Cookie",
                        "cv_session=deadbeefcafebabe; Path=/; HttpOnly; SameSite=Lax",
                    )
                    self.end_headers()
                    return
                if self.path == "/api/action":
                    self.send_response(200)
                    self.send_header("Content-Type", "text/plain")
                    self.end_headers()
                    self.wfile.write(b"Action processed")
                    return
                self.send_response(404)
                self.end_headers()

            def do_GET(self) -> None:
                seen_hosts.append(self.headers.get("Host", ""))
                seen_origins.append(self.headers.get("Origin"))
                if self.headers.get("Host", "").startswith("evil.example.com"):
                    self.send_response(403)
                    self.end_headers()
                    self.wfile.write(b"Unknown host")
                    return
                if self.path.startswith("/api/state"):
                    if "cv_session=deadbeefcafebabe" not in self.headers.get("Cookie", ""):
                        self.send_response(401)
                        self.end_headers()
                        return
                    body = json.dumps({"recentFolders": [], "authorizedFolders": ["C:/lib"]}).encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return
                if self.path.startswith("/api/feed"):
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.send_header("Cache-Control", "no-cache")
                    self.end_headers()
                    evt = (
                        b": keepalive\n\n"
                        b"event: new-image\n"
                        b'data: {"folder":"C:/lib","path":"C:/lib/x.png","name":"x.png","mtime":1234}\n\n'
                    )
                    self.wfile.write(evt)
                    self.wfile.flush()
                    time.sleep(0.1)
                    return
                self.send_response(404)
                self.end_headers()

        port = alloc_ports(1)[0]
        server = http.server.ThreadingHTTPServer(("127.0.0.1", port), MockHandler)
        t = threading.Thread(target=server.serve_forever, daemon=True)
        t.start()
        try:
            client = MobileFeedClient("127.0.0.1", port)
            login_resp = client.login("s3cr3t_pw")
            self.assertEqual(login_resp.status, 303)
            self.assertEqual(client.cookie, "cv_session=deadbeefcafebabe")

            state = client.get_state()
            self.assertEqual(state.status, 200)
            client.assert_no_cors(state)
            self.assertEqual(state.json()["authorizedFolders"], ["C:/lib"])

            evil = client.request(
                "GET",
                "/api/state",
                host_header="evil.example.com:4882",
                origin="https://evil.example.com",
            )
            self.assertEqual(evil.status, 403)
            self.assertIn("evil.example.com:4882", seen_hosts)
            self.assertIn("https://evil.example.com", seen_origins)

            with client.open_sse("/api/feed", query={"folder": "C:/lib"}) as sse:
                ev = sse.next_event(timeout=3.0)
                self.assertEqual(ev.event, "new-image")
                self.assertEqual(ev.json()["name"], "x.png")
        finally:
            server.shutdown()
            server.server_close()

    def test_json_rpc_client_and_lossy_stderr(self) -> None:
        worker_code = (
            "import json, sys\n"
            "sys.stderr.buffer.write(b'invalid-utf8-\\xff\\xfe-log\\n')\n"
            "sys.stderr.buffer.flush()\n"
            "for line in sys.stdin:\n"
            "    req = json.loads(line)\n"
            "    if req['method'] == 'echo':\n"
            "        sys.stdout.write(json.dumps({'jsonrpc':'2.0','id':req['id'],'result':req.get('params')})+'\\n')\n"
            "        sys.stdout.flush()\n"
            "    elif req['method'] == 'notify_then_ok':\n"
            "        sys.stdout.write(json.dumps({'jsonrpc':'2.0','method':'progress','params':{'pct':50}})+'\\n')\n"
            "        sys.stdout.write(json.dumps({'jsonrpc':'2.0','id':req['id'],'result':'done'})+'\\n')\n"
            "        sys.stdout.flush()\n"
            "    else:\n"
            "        sys.stdout.write(json.dumps({'jsonrpc':'2.0','id':req['id'],'error':{'code':-32601,'message':'Method not found'}})+'\\n')\n"
            "        sys.stdout.flush()\n"
        )
        with JsonRpcClient([sys.executable, "-u", "-c", worker_code]) as rpc:
            res = rpc.call("echo", {"hello": "한글"})
            self.assertEqual(res, {"hello": "한글"})

            res2 = rpc.call("notify_then_ok")
            self.assertEqual(res2, "done")
            notif = rpc.wait_notification(lambda m: m.get("method") == "progress", timeout=3.0)
            self.assertEqual(notif["params"]["pct"], 50)

            with self.assertRaises(JsonRpcError) as ctx:
                rpc.call("unknown_method")
            self.assertEqual(ctx.exception.code, -32601)

            deadline = time.monotonic() + 2.0
            while not rpc.stderr_lines() and time.monotonic() < deadline:
                time.sleep(0.02)
            self.assertIn("invalid-utf8-\ufffd\ufffd-log", rpc.stderr_text())

    def test_sse_persistent_stream_close_unblocks_and_multiline_id(self) -> None:
        handler_release = threading.Event()
        handler_entered_sleep = threading.Event()

        class PersistentSseHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: object) -> None:
                return

            def do_GET(self) -> None:
                if self.path.startswith("/api/feed"):
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.send_header("Cache-Control", "no-cache")
                    self.end_headers()
                    payload = (
                        b"id: 42\n"
                        b"event: notice\n"
                        b"data: first line\n"
                        b"data: second line\n\n"
                        b"event: tick\n"
                        b"data: after-id\n\n"
                    )
                    self.wfile.write(payload)
                    self.wfile.flush()
                    handler_entered_sleep.set()
                    handler_release.wait(timeout=3.5)
                    return
                self.send_response(404)
                self.end_headers()

        class FastCloseServer(http.server.ThreadingHTTPServer):
            daemon_threads = True
            block_on_close = False

        port = alloc_ports(1)[0]
        server = FastCloseServer(("127.0.0.1", port), PersistentSseHandler)
        t = threading.Thread(target=server.serve_forever, daemon=True)
        t.start()
        try:
            client = MobileFeedClient("127.0.0.1", port)
            sse = client.open_sse("/api/feed", timeout=5.0)
            try:
                ev1 = sse.next_event(timeout=3.0)
                self.assertEqual(ev1.event, "notice")
                self.assertEqual(ev1.data, "first line\nsecond line")
                self.assertEqual(ev1.id, "42")

                ev2 = sse.next_event(timeout=3.0)
                self.assertEqual(ev2.event, "tick")
                self.assertEqual(ev2.data, "after-id")
                self.assertEqual(ev2.id, "42")

                self.assertTrue(handler_entered_sleep.wait(timeout=2.0))
            finally:
                t0 = time.perf_counter()
                sse.close()
                close_elapsed = time.perf_counter() - t0
            self.assertLess(
                close_elapsed,
                0.5,
                f"Persistent SSE close took {close_elapsed:.3f}s (expected < 0.5s)",
            )
            self.assertFalse(
                sse._thread.is_alive(),
                "SSE reader thread remained alive after close()",
            )
        finally:
            handler_release.set()
            server.shutdown()
            server.server_close()

    def test_sqlite_v3_oracle_accepts_autoindex_and_rejects_binary_unique(self) -> None:
        with TempWorkspace() as ws:
            auto_db = ws.app_data_dir / "autoindex_v3.db"
            conn = sqlite3.connect(str(auto_db))
            conn.execute("PRAGMA journal_mode=WAL")
            conn.executescript(self._v3_ddl(folder_nocase_index=True))
            conn.commit()
            conn.close()

            with SqliteV3Oracle(auto_db) as oracle:
                oracle.assert_v3_schema()

            bad_db = ws.app_data_dir / "binary_unique.db"
            conn2 = sqlite3.connect(str(bad_db))
            conn2.execute("PRAGMA journal_mode=WAL")
            conn2.executescript(
                self._v3_ddl(folder_nocase_index=True).replace(
                    "path TEXT NOT NULL UNIQUE COLLATE NOCASE",
                    "path TEXT NOT NULL UNIQUE",
                )
            )
            conn2.commit()
            conn2.close()

            with SqliteV3Oracle(bad_db) as bad_oracle:
                with self.assertRaises(OracleError):
                    bad_oracle.assert_v3_schema()

    def test_mobile_feed_multi_set_cookie_and_case_insensitive_host_header(self) -> None:
        class MultiCookieHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: object) -> None:
                return

            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                _ = self.rfile.read(length)
                if self.path == "/login":
                    self.send_response(303)
                    self.send_header("Set-Cookie", "cv_session=tok123abc; Path=/; HttpOnly")
                    self.send_header("Set-Cookie", "theme=dark; Path=/")
                    self.end_headers()
                    return
                self.send_response(404)
                self.end_headers()

        port = alloc_ports(1)[0]
        server = http.server.ThreadingHTTPServer(("127.0.0.1", port), MultiCookieHandler)
        t = threading.Thread(target=server.serve_forever, daemon=True)
        t.start()
        try:
            client = MobileFeedClient("127.0.0.1", port)
            hdrs = client._build_headers(
                {"host": "override.example.com"},
                host_header="evil.example.com",
            )
            host_keys = [k for k in hdrs if k.lower() == "host"]
            self.assertEqual(len(host_keys), 1)
            self.assertEqual(hdrs[host_keys[0]], "override.example.com")

            resp = client.login("pw123")
            self.assertEqual(resp.status, 303)
            self.assertEqual(client.cookie, "cv_session=tok123abc")
        finally:
            server.shutdown()
            server.server_close()

    def test_json_rpc_client_concurrent_large_writes(self) -> None:
        from concurrent.futures import ThreadPoolExecutor

        worker_code = (
            "import json, sys\n"
            "for line in sys.stdin:\n"
            "    req = json.loads(line)\n"
            "    sys.stdout.write(json.dumps({'jsonrpc':'2.0','id':req['id'],'result':req['params']})+'\\n')\n"
            "    sys.stdout.flush()\n"
        )
        with JsonRpcClient([sys.executable, "-u", "-c", worker_code]) as rpc:
            def run_one(idx: int) -> tuple[int, int, str]:
                marker = f"m{idx}_"
                blob = (marker * 25_000)[:72_000]
                res = rpc.call("echo", {"idx": idx, "blob": blob}, timeout=15.0)
                return int(res["idx"]), len(res["blob"]), str(res["blob"][:len(marker)])

            with ThreadPoolExecutor(max_workers=6) as pool:
                results = list(pool.map(run_one, range(12)))
            self.assertEqual(len(results), 12)
            for idx, (got_idx, got_len, got_prefix) in enumerate(results):
                self.assertEqual(got_idx, idx)
                self.assertEqual(got_len, 72_000)
                self.assertEqual(got_prefix, f"m{idx}_")

    def test_sqlite_v3_oracle_rejects_non_leading_composite_nocase_index(self) -> None:
        with TempWorkspace() as ws:
            db_path = ws.app_data_dir / "bad_composite_v3.db"
            conn = sqlite3.connect(str(db_path))
            conn.execute("PRAGMA journal_mode=WAL")
            bad_ddl = self._v3_ddl(folder_nocase_index=False).replace(
                "path TEXT NOT NULL UNIQUE COLLATE NOCASE",
                "path TEXT NOT NULL",
            )
            conn.executescript(
                bad_ddl
                + """
                CREATE INDEX idx_images_bad_composite
                    ON images(name, path COLLATE NOCASE, folder COLLATE NOCASE);
                INSERT INTO images (
                    path, name, folder, mtime, size, width, height, batch_key
                )
                VALUES ('C:/lib/a.png', 'a.png', 'ab/', 1000, 123, 64, 64, 1);
                INSERT INTO image_prompts (image_id, prompt) VALUES (1, '1girl');
                INSERT INTO image_raw (image_id, raw_metadata) VALUES (1, '{}');
                """
            )
            conn.commit()
            conn.close()

            with SqliteV3Oracle(db_path) as oracle:
                with self.assertRaises(OracleError):
                    oracle.assert_v3_schema()
                with self.assertRaises(OracleError):
                    oracle.assert_normalized_paths()

    def test_sqlite_v3_oracle_rejects_legacy_inline_columns(self) -> None:
        with TempWorkspace() as ws:
            cases = {
                "images_prompt": self._v3_ddl().replace(
                    "prompt_summary TEXT,",
                    "prompt TEXT,\n    prompt_summary TEXT,",
                ),
                "images_raw": self._v3_ddl().replace(
                    "prompt_summary TEXT,",
                    "raw TEXT,\n    prompt_summary TEXT,",
                ),
                "image_raw_legacy_col": self._v3_ddl().replace(
                    "raw_metadata TEXT NOT NULL",
                    "raw TEXT NOT NULL",
                ),
            }
            for name, ddl in cases.items():
                with self.subTest(case=name):
                    db_path = ws.app_data_dir / f"{name}.db"
                    conn = sqlite3.connect(str(db_path))
                    conn.execute("PRAGMA journal_mode=WAL")
                    conn.executescript(ddl)
                    conn.commit()
                    conn.close()
                    with SqliteV3Oracle(db_path) as oracle:
                        with self.assertRaises(OracleError):
                            oracle.assert_v3_schema()

    def test_wait_for_gpui_ready_handles_zero_exit(self) -> None:
        with TempWorkspace() as ws:
            # Premature rc=0 before settings/DB exist must fail fast instead of waiting for timeout.
            proc_premature = ws.spawn([sys.executable, "-c", "import sys; sys.exit(0)"])
            proc_premature.wait(timeout=5.0)
            t0 = time.monotonic()
            with self.assertRaises(AssertionError) as ctx:
                wait_for_gpui_ready(proc_premature, ws.app_data_dir, timeout=10.0, poll_interval=0.1)
            elapsed = time.monotonic() - t0
            self.assertLess(elapsed, 2.0, f"Expected fail-fast on rc=0, took {elapsed:.2f}s")
            self.assertIn("exited prematurely (rc=0) before readiness", str(ctx.exception))

            # Clean rc=0 AFTER settings.json + WAL DB are ready must return the parsed settings dict.
            (ws.app_data_dir / "settings.json").write_text(
                json.dumps({"session": {"recentFolders": ["C:/ready"]}}),
                encoding="utf-8",
            )
            db_path = ws.app_data_dir / ".image_manager_v3.db"
            conn = sqlite3.connect(str(db_path))
            conn.execute("PRAGMA journal_mode=WAL")
            conn.executescript(self._v3_ddl())
            conn.commit()
            conn.close()

            proc_ready = ws.spawn([sys.executable, "-c", "import sys; sys.exit(0)"])
            proc_ready.wait(timeout=5.0)
            data = wait_for_gpui_ready(
                proc_ready,
                ws.app_data_dir,
                timeout=5.0,
                poll_interval=0.1,
                settings_pred=lambda d: "C:/ready" in d.get("session", {}).get("recentFolders", []),
            )
            self.assertEqual(data["session"]["recentFolders"], ["C:/ready"])

    def test_sqlite_v3_oracle_rejects_orphans_in_prompts_raw_and_fts(self) -> None:
        with TempWorkspace() as ws:
            orphan_sql = {
                "image_prompts": "INSERT INTO image_prompts (image_id, prompt) VALUES (999, 'orphan');",
                "image_raw": "INSERT INTO image_raw (image_id, raw_metadata) VALUES (999, '{}');",
                "image_fts": "INSERT INTO image_fts (rowid, name, prompt, negative_prompt) VALUES (999, 'orphan.png', 'orphan', '');",
            }
            for child, stmt in orphan_sql.items():
                with self.subTest(child=child):
                    db_path = ws.app_data_dir / f"orphan_{child}.db"
                    conn = sqlite3.connect(str(db_path))
                    conn.execute("PRAGMA journal_mode=WAL")
                    conn.execute("PRAGMA foreign_keys=OFF")
                    conn.executescript(self._v3_ddl() + stmt)
                    conn.commit()
                    conn.close()
                    with SqliteV3Oracle(db_path) as oracle:
                        oracle.assert_v3_schema()
                        with self.assertRaises(OracleError):
                            oracle.assert_no_orphans()

    def test_sqlite_v3_oracle_rejects_bad_batch_keys_via_image_prompts(self) -> None:
        with TempWorkspace() as ws:
            cases = {
                "inconsistent": """
                    INSERT INTO images (path, name, folder, mtime, size, width, height, batch_key)
                    VALUES
                        ('C:/lib/a.png', 'a.png', 'C:/lib', 1, 10, 64, 64, 101),
                        ('C:/lib/b.png', 'b.png', 'C:/lib', 2, 10, 64, 64, 202);
                    INSERT INTO image_prompts (image_id, prompt)
                    VALUES (1, '1girl, lantern'), (2, '  1girl, lantern  ');
                """,
                "zero_for_non_empty": """
                    INSERT INTO images (path, name, folder, mtime, size, width, height, batch_key)
                    VALUES ('C:/lib/a.png', 'a.png', 'C:/lib', 1, 10, 64, 64, 0);
                    INSERT INTO image_prompts (image_id, prompt) VALUES (1, '1girl, lantern');
                """,
                "nonzero_for_empty": """
                    INSERT INTO images (path, name, folder, mtime, size, width, height, batch_key)
                    VALUES ('C:/lib/a.png', 'a.png', 'C:/lib', 1, 10, 64, 64, 777);
                """,
            }
            for name, inserts in cases.items():
                with self.subTest(case=name):
                    db_path = ws.app_data_dir / f"batch_{name}.db"
                    conn = sqlite3.connect(str(db_path))
                    conn.execute("PRAGMA journal_mode=WAL")
                    conn.executescript(self._v3_ddl() + inserts)
                    conn.commit()
                    conn.close()
                    with SqliteV3Oracle(db_path) as oracle:
                        with self.assertRaises(OracleError):
                            oracle.assert_batch_keys()

    def test_mobile_feed_login_handles_clearing_cookie_before_token(self) -> None:
        class ClearingCookieHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: object) -> None:
                return

            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                _ = self.rfile.read(length)
                if self.path == "/login":
                    self.send_response(303)
                    self.send_header("Set-Cookie", "cv_session=; Path=/; Max-Age=0")
                    self.send_header(
                        "Set-Cookie",
                        "cv_session=fresh_token_999; Path=/; HttpOnly",
                    )
                    self.end_headers()
                    return
                if self.path == "/logout":
                    self.send_response(303)
                    self.send_header("Set-Cookie", "cv_session=old_tok; Path=/")
                    self.send_header("Set-Cookie", "cv_session=; Path=/; Max-Age=0")
                    self.end_headers()
                    return
                self.send_response(404)
                self.end_headers()

        port = alloc_ports(1)[0]
        server = http.server.ThreadingHTTPServer(("127.0.0.1", port), ClearingCookieHandler)
        t = threading.Thread(target=server.serve_forever, daemon=True)
        t.start()
        try:
            client = MobileFeedClient("127.0.0.1", port)
            resp = client.login("pw123")
            self.assertEqual(resp.status, 303)
            self.assertEqual(client.cookie, "cv_session=fresh_token_999")
        finally:
            server.shutdown()
            server.server_close()

    def test_json_rpc_client_immediate_eof_after_worker_exit(self) -> None:
        with JsonRpcClient([sys.executable, "-c", "pass"]) as rpc:
            rpc._stdout_thread.join(timeout=3.0)
            self.assertFalse(rpc._stdout_thread.is_alive())
            t0 = time.perf_counter()
            with self.assertRaises(EOFError):
                rpc.call("ping", timeout=10.0)
            elapsed = time.perf_counter() - t0
            self.assertLess(
                elapsed,
                0.5,
                f"JsonRpcClient.call() blocked {elapsed:.3f}s after worker EOF",
            )


class TestTargetsAndTagging(unittest.TestCase):
    def test_probe_all_and_strict_require(self) -> None:
        reg = TargetRegistry(REPO_ROOT)
        report = reg.probe_all()
        self.assertIn("python", report.ready_names)
        self.assertIn("cargo", report.ready_names)
        self.assertIn("v3-produce", report.ready_names)

        # Unbuilt future targets must raise TargetNotReadyError (never SkipTest)
        for missing_name in ("gpui-app", "ml-worker", "comfy-core"):
            info = reg.get(missing_name)
            if info.status != "ready":
                with self.assertRaises(TargetNotReadyError):
                    reg.require(missing_name)

    def test_invalid_override_raises_target_config_error(self) -> None:
        old = os.environ.get("COMFYVIEW_E2E_NAS_FEED_BIN")
        os.environ["COMFYVIEW_E2E_NAS_FEED_BIN"] = str(REPO_ROOT / "nonexistent_bin_xyz.exe")
        try:
            reg = TargetRegistry(REPO_ROOT)
            with self.assertRaises(TargetConfigError):
                reg.get("nas-feed", refresh=True)
        finally:
            if old is None:
                os.environ.pop("COMFYVIEW_E2E_NAS_FEED_BIN", None)
            else:
                os.environ["COMFYVIEW_E2E_NAS_FEED_BIN"] = old

    def test_e2e_test_decorator_metadata(self) -> None:
        @e2e_test(tier=2, area="FA1,FA4")
        class DummyCase(unittest.TestCase):
            def test_sample(self) -> None:
                pass

        tc = DummyCase("test_sample")
        tier, areas, tid = get_test_metadata(tc)
        self.assertEqual(tier, 2)
        self.assertEqual(areas, ("FA1", "FA4"))
        self.assertTrue(tid.endswith("DummyCase.test_sample"))

    def test_runner_strict_rejects_skips_and_broken_override(self) -> None:
        from tests.e2e.run_e2e import E2ETestResult, main as run_e2e_main

        class SkipCase(unittest.TestCase):
            @unittest.skip("must fail in strict mode")
            def test_skipped(self) -> None:
                pass

        res = E2ETestResult(strict=True, verbosity=0)
        unittest.TestSuite([SkipCase("test_skipped")]).run(res)
        self.assertEqual(len(res.records), 1)
        self.assertEqual(res.records[0].status, "FAIL")

        old = os.environ.get("COMFYVIEW_E2E_GPUI_BIN")
        os.environ["COMFYVIEW_E2E_GPUI_BIN"] = str(REPO_ROOT / "does_not_exist_gpui.exe")
        try:
            rc = run_e2e_main(["--probe-only"])
            self.assertEqual(rc, 2)
        finally:
            if old is None:
                os.environ.pop("COMFYVIEW_E2E_GPUI_BIN", None)
            else:
                os.environ["COMFYVIEW_E2E_GPUI_BIN"] = old

    def test_runner_honors_root_override_and_preserves_failed_test_with_area(self) -> None:
        import tests.e2e.run_e2e as run_e2e_mod

        old_root = os.environ.get("COMFYVIEW_E2E_ROOT")
        os.environ["COMFYVIEW_E2E_ROOT"] = str(REPO_ROOT / "nonexistent_root_dir_xyz")
        try:
            rc = run_e2e_mod.main(["--probe-only"])
            self.assertEqual(rc, 2)
        finally:
            if old_root is None:
                os.environ.pop("COMFYVIEW_E2E_ROOT", None)
            else:
                os.environ["COMFYVIEW_E2E_ROOT"] = old_root

        with TempWorkspace() as ws:
            fake_e2e = ws.root / "fake_e2e"
            tier1 = fake_e2e / "tier1"
            tier1.mkdir(parents=True, exist_ok=True)
            (fake_e2e / "__init__.py").write_text("", encoding="utf-8")
            (tier1 / "__init__.py").write_text("", encoding="utf-8")
            (tier1 / "test_broken_import.py").write_text(
                "import nonexistent_module_xyz_12345\n", encoding="utf-8"
            )
            orig_e2e_dir = run_e2e_mod.E2E_DIR
            orig_repo_root = run_e2e_mod.REPO_ROOT
            run_e2e_mod.E2E_DIR = fake_e2e
            run_e2e_mod.REPO_ROOT = ws.root
            try:
                suite = run_e2e_mod._discover_tier_suite([1], {"FA1"})
                res = run_e2e_mod._run_suite(suite, strict=True, failfast=False, verbosity=0)
                self.assertEqual(len(res.records), 1)
                self.assertEqual(res.records[0].status, "ERROR")
            finally:
                run_e2e_mod.E2E_DIR = orig_e2e_dir
                run_e2e_mod.REPO_ROOT = orig_repo_root
                for mod_name in list(sys.modules.keys()):
                    if mod_name == "tier1" or mod_name.startswith("tier1."):
                        sys.modules.pop(mod_name, None)
                importlib.invalidate_caches()

    def test_target_registry_archived_src_tauri_ignores_stale_binary(self) -> None:
        with TempWorkspace() as ws:
            gpui_manifest = ws.root / "apps" / "comfyview-gpui" / "Cargo.toml"
            gpui_manifest.parent.mkdir(parents=True, exist_ok=True)
            gpui_manifest.write_text('[package]\nname = "comfyview-gpui"\n', encoding="utf-8")

            stale_bin = ws.root / "target_test" / "debug" / _exe_name("comfy-view")
            stale_bin.parent.mkdir(parents=True, exist_ok=True)
            stale_bin.write_bytes(b"stale-binary-placeholder")

            reg = TargetRegistry(ws.root)
            info = reg.get("src-tauri", refresh=True)
            self.assertEqual(info.status, "archived")
            self.assertIsNone(info.path)

    def test_target_registry_discovers_both_target_test_e2e_and_target_test(self) -> None:
        with TempWorkspace() as ws:
            gpui_manifest = ws.root / "apps" / "comfyview-gpui" / "Cargo.toml"
            gpui_manifest.parent.mkdir(parents=True, exist_ok=True)
            gpui_manifest.write_text('[package]\nname = "comfyview-gpui"\n', encoding="utf-8")

            exe = _exe_name("comfyview-gpui")
            tt_bin = ws.root / "target_test" / "debug" / exe
            tt_bin.parent.mkdir(parents=True, exist_ok=True)
            tt_bin.write_bytes(b"target-test-bin")

            old_td = os.environ.pop("COMFYVIEW_E2E_CARGO_TARGET_DIR", None)
            old_gpui = os.environ.pop("COMFYVIEW_E2E_GPUI_BIN", None)
            old_port = os.environ.pop("SCCACHE_SERVER_PORT", None)
            try:
                reg = TargetRegistry(ws.root)
                self.assertEqual(
                    reg.cargo_target_dir,
                    (ws.root / "target_test_e2e").resolve(),
                )
                info_tt = reg.get("gpui-app", refresh=True)
                self.assertEqual(info_tt.status, "ready")
                self.assertEqual(info_tt.path, tt_bin.resolve())

                e2e_bin = ws.root / "target_test_e2e" / "debug" / exe
                e2e_bin.parent.mkdir(parents=True, exist_ok=True)
                e2e_bin.write_bytes(b"target-test-e2e-bin")

                info_e2e = reg.get("gpui-app", refresh=True)
                self.assertEqual(info_e2e.status, "ready")
                self.assertEqual(info_e2e.path, e2e_bin.resolve())

                c_env = reg.child_env()
                self.assertEqual(c_env["SCCACHE_SERVER_PORT"], "4231")
            finally:
                if old_td is not None:
                    os.environ["COMFYVIEW_E2E_CARGO_TARGET_DIR"] = old_td
                if old_gpui is not None:
                    os.environ["COMFYVIEW_E2E_GPUI_BIN"] = old_gpui
                if old_port is not None:
                    os.environ["SCCACHE_SERVER_PORT"] = old_port

    def test_target_registry_worktree_gitfile_falls_back_to_main_repo_target(self) -> None:
        with TempWorkspace() as ws:
            main_repo = ws.root / "main_repo"
            wt_gitdir = main_repo / ".git" / "worktrees" / "wt1"
            wt_gitdir.mkdir(parents=True, exist_ok=True)
            (wt_gitdir / "commondir").write_text("../..\n", encoding="utf-8")

            exe = _exe_name("comfyview-gpui")
            shared_bin = main_repo / "target" / "release" / exe
            shared_bin.parent.mkdir(parents=True, exist_ok=True)
            shared_bin.write_bytes(b"shared-worktree-release-bin")

            wt_root = ws.root / "linked_worktree"
            gpui_manifest = wt_root / "apps" / "comfyview-gpui" / "Cargo.toml"
            gpui_manifest.parent.mkdir(parents=True, exist_ok=True)
            gpui_manifest.write_text('[package]\nname = "comfyview-gpui"\n', encoding="utf-8")

            old_td = os.environ.pop("COMFYVIEW_E2E_CARGO_TARGET_DIR", None)
            old_gpui = os.environ.pop("COMFYVIEW_E2E_GPUI_BIN", None)
            try:
                # Without a `.git` file, synthetic directories must stay awaiting_build.
                reg_plain = TargetRegistry(wt_root)
                self.assertEqual(reg_plain.get("gpui-app", refresh=True).status, "awaiting_build")

                # With a linked worktree `.git` file, fallback discovers main repo's built binary.
                (wt_root / ".git").write_text(f"gitdir: {wt_gitdir}\n", encoding="utf-8")
                reg_wt = TargetRegistry(wt_root)
                info = reg_wt.get("gpui-app", refresh=True)
                self.assertEqual(info.status, "ready")
                self.assertEqual(info.source, "worktree_shared_target")
                self.assertEqual(info.path, shared_bin.resolve())
            finally:
                if old_td is not None:
                    os.environ["COMFYVIEW_E2E_CARGO_TARGET_DIR"] = old_td
                if old_gpui is not None:
                    os.environ["COMFYVIEW_E2E_GPUI_BIN"] = old_gpui

    @contextlib.contextmanager
    def _fake_tier1_runner(
        self,
        ws: TempWorkspace,
        files: dict[str, str],
    ):
        import tests.e2e.run_e2e as run_e2e_mod

        fake_e2e = ws.root / f"fake_e2e_{time.monotonic_ns()}"
        tier1 = fake_e2e / "tier1"
        tier1.mkdir(parents=True, exist_ok=True)
        (fake_e2e / "__init__.py").write_text("", encoding="utf-8")
        (tier1 / "__init__.py").write_text("", encoding="utf-8")
        for fname, src in files.items():
            (tier1 / fname).write_text(src, encoding="utf-8")

        for mod_name in list(sys.modules.keys()):
            if mod_name == "tier1" or mod_name.startswith("tier1."):
                sys.modules.pop(mod_name, None)
        importlib.invalidate_caches()

        orig_e2e_dir = run_e2e_mod.E2E_DIR
        orig_repo_root = run_e2e_mod.REPO_ROOT
        sys.path.insert(0, str(fake_e2e))
        run_e2e_mod.E2E_DIR = fake_e2e
        run_e2e_mod.REPO_ROOT = fake_e2e
        try:
            yield run_e2e_mod
        finally:
            run_e2e_mod.E2E_DIR = orig_e2e_dir
            run_e2e_mod.REPO_ROOT = orig_repo_root
            if str(fake_e2e) in sys.path:
                sys.path.remove(str(fake_e2e))
            for mod_name in list(sys.modules.keys()):
                if mod_name == "tier1" or mod_name.startswith("tier1."):
                    sys.modules.pop(mod_name, None)
            importlib.invalidate_caches()

    def test_runner_rejects_failing_subtest_in_e2e_and_probe_modes(self) -> None:
        import tests.e2e.run_e2e as run_e2e_mod

        test_src = (
            "import unittest\n"
            "from tests.e2e.lib.targets import TargetNotReadyError\n"
            "from tests.e2e.lib.workspace import e2e_test\n"
            "@e2e_test(tier=1, area='FA1')\n"
            "class SubTestCases(unittest.TestCase):\n"
            "    def test_a_pass(self):\n"
            "        self.assertEqual(1, 1)\n"
            "    def test_b_subtests(self):\n"
            "        with self.subTest(case='ok'):\n"
            "            self.assertTrue(True)\n"
            "        with self.subTest(case='fail'):\n"
            "            self.fail('boom subtest failure')\n"
            "        with self.subTest(case='not_ready'):\n"
            "            raise TargetNotReadyError('not built')\n"
            "        with self.subTest(case='err'):\n"
            "            raise RuntimeError('subtest boom')\n"
        )
        with TempWorkspace() as ws:
            report_path = ws.output_dir / "subtest_report.json"
            ff_report_path = ws.output_dir / "subtest_failfast.json"
            with self._fake_tier1_runner(ws, {"test_subtest_alpha.py": test_src}) as mod:
                with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(
                    io.StringIO()
                ):
                    rc = mod.main(["--tier", "1", "--json-report", str(report_path)])
                self.assertEqual(rc, 1)
                payload = json.loads(report_path.read_text(encoding="utf-8"))
                self.assertFalse(payload["ok"])
                self.assertFalse(payload["was_successful"])
                self.assertEqual(payload["counts"]["passed"], 1)
                self.assertEqual(payload["counts"]["failed"], 3)

                by_id = {r["id"]: r for r in payload["records"]}
                sub_recs = [r for r in payload["records"] if "test_b_subtests" in r["id"]]
                self.assertEqual(len(sub_recs), 3)
                for r in sub_recs:
                    self.assertEqual(r["tier"], 1)
                    self.assertEqual(r["area"], ["FA1"])
                fail_rec = next(r for r in sub_recs if "case='fail'" in r["id"])
                nr_rec = next(r for r in sub_recs if "case='not_ready'" in r["id"])
                err_rec = next(r for r in sub_recs if "case='err'" in r["id"])
                self.assertEqual(fail_rec["status"], "FAIL")
                self.assertEqual(nr_rec["status"], "FAIL")
                self.assertEqual(err_rec["status"], "ERROR")
                self.assertTrue(any(k.endswith("test_a_pass") for k in by_id))

                with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(
                    io.StringIO()
                ):
                    ff_rc = mod.main(
                        ["--tier", "1", "--failfast", "--json-report", str(ff_report_path)]
                    )
                self.assertEqual(ff_rc, 1)
                ff_payload = json.loads(ff_report_path.read_text(encoding="utf-8"))
                self.assertFalse(ff_payload["ok"])
                # Must stop immediately on first failing subtest instead of running all 3
                self.assertEqual(ff_payload["counts"]["failed"], 1)
                self.assertLess(len(ff_payload["records"]), 4)

            # Also verify --probe-only catches a failing subTest
            class ProbeSubCase(unittest.TestCase):
                def test_pass(self) -> None:
                    self.assertTrue(True)

                def test_sub_fail(self) -> None:
                    with self.subTest(k=1):
                        self.fail("probe subtest fail")

            orig_discover = run_e2e_mod._discover_self_tests
            run_e2e_mod._discover_self_tests = lambda: unittest.TestSuite(
                [ProbeSubCase("test_pass"), ProbeSubCase("test_sub_fail")]
            )
            probe_report = ws.output_dir / "probe_subtest.json"
            try:
                with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(
                    io.StringIO()
                ):
                    rc_probe = run_e2e_mod.main(
                        ["--probe-only", "--json-report", str(probe_report)]
                    )
                self.assertEqual(rc_probe, 1)
                probe_data = json.loads(probe_report.read_text(encoding="utf-8"))
                self.assertFalse(probe_data["ok"])
                self.assertFalse(probe_data["self_tests"]["was_successful"])
                self.assertEqual(probe_data["self_tests"]["failed"], 1)
            finally:
                run_e2e_mod._discover_self_tests = orig_discover

    def test_runner_subtest_skiptest_strict_vs_non_strict(self) -> None:
        test_src = (
            "import unittest\n"
            "from tests.e2e.lib.workspace import e2e_test\n"
            "@e2e_test(tier=1, area='FA2')\n"
            "class SubSkipCase(unittest.TestCase):\n"
            "    def test_sub_skip(self):\n"
            "        with self.subTest(case='s'):\n"
            "            self.skipTest('skipped subtest')\n"
        )
        with TempWorkspace() as ws:
            strict_rep = ws.output_dir / "sub_skip_strict.json"
            nonstrict_rep = ws.output_dir / "sub_skip_nonstrict.json"
            with self._fake_tier1_runner(ws, {"test_subtest_skip.py": test_src}) as mod:
                with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(
                    io.StringIO()
                ):
                    rc_strict = mod.main(["--tier", "1", "--json-report", str(strict_rep)])
                self.assertEqual(rc_strict, 1)
                strict_data = json.loads(strict_rep.read_text(encoding="utf-8"))
                self.assertFalse(strict_data["ok"])
                self.assertEqual(strict_data["records"][0]["status"], "FAIL")
                self.assertEqual(strict_data["records"][0]["tier"], 1)
                self.assertEqual(strict_data["records"][0]["area"], ["FA2"])
                self.assertIn("case='s'", strict_data["records"][0]["id"])

                with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(
                    io.StringIO()
                ):
                    rc_nonstrict = mod.main(
                        ["--tier", "1", "--no-strict", "--json-report", str(nonstrict_rep)]
                    )
                self.assertEqual(rc_nonstrict, 0)
                nonstrict_data = json.loads(nonstrict_rep.read_text(encoding="utf-8"))
                self.assertTrue(nonstrict_data["ok"])
                self.assertTrue(nonstrict_data["was_successful"])
                self.assertEqual(nonstrict_data["records"][0]["status"], "SKIP")
                self.assertEqual(nonstrict_data["records"][0]["tier"], 1)
                self.assertEqual(nonstrict_data["records"][0]["area"], ["FA2"])

    def test_runner_expected_failure_and_unexpected_success_strict_vs_non_strict(self) -> None:
        xfail_src = (
            "import unittest\n"
            "from tests.e2e.lib.workspace import e2e_test\n"
            "@e2e_test(tier=1, area='FA3')\n"
            "class XFailCases(unittest.TestCase):\n"
            "    def test_pass(self):\n"
            "        self.assertTrue(True)\n"
            "    @unittest.expectedFailure\n"
            "    def test_xfail(self):\n"
            "        self.fail('known broken')\n"
        )
        xpass_src = (
            "import unittest\n"
            "from tests.e2e.lib.workspace import e2e_test\n"
            "@e2e_test(tier=1, area='FA3')\n"
            "class XPassCases(unittest.TestCase):\n"
            "    @unittest.expectedFailure\n"
            "    def test_xpass(self):\n"
            "        self.assertTrue(True)\n"
        )
        with TempWorkspace() as ws:
            strict_xf = ws.output_dir / "xfail_strict.json"
            nonstrict_xf = ws.output_dir / "xfail_nonstrict.json"
            with self._fake_tier1_runner(ws, {"test_xfail_mod.py": xfail_src}) as mod:
                with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(
                    io.StringIO()
                ):
                    rc_s = mod.main(["--tier", "1", "--json-report", str(strict_xf)])
                self.assertEqual(rc_s, 1)
                data_s = json.loads(strict_xf.read_text(encoding="utf-8"))
                self.assertFalse(data_s["ok"])
                self.assertFalse(data_s["was_successful"])
                self.assertEqual(data_s["counts"]["failed"], 1)

                with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(
                    io.StringIO()
                ):
                    rc_ns = mod.main(
                        ["--tier", "1", "--no-strict", "--json-report", str(nonstrict_xf)]
                    )
                self.assertEqual(rc_ns, 0)
                data_ns = json.loads(nonstrict_xf.read_text(encoding="utf-8"))
                self.assertTrue(data_ns["ok"])
                self.assertTrue(data_ns["was_successful"])
                self.assertEqual(data_ns["counts"]["xfail"], 1)
                self.assertEqual(data_ns["counts"]["expected_failures"], 1)

            strict_xp = ws.output_dir / "xpass_strict.json"
            nonstrict_xp = ws.output_dir / "xpass_nonstrict.json"
            with self._fake_tier1_runner(ws, {"test_xpass_mod.py": xpass_src}) as mod:
                for flag, out_p in (
                    ([], strict_xp),
                    (["--no-strict"], nonstrict_xp),
                ):
                    with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(
                        io.StringIO()
                    ):
                        rc_xp = mod.main(["--tier", "1", *flag, "--json-report", str(out_p)])
                    self.assertEqual(rc_xp, 1)
                    xp_data = json.loads(out_p.read_text(encoding="utf-8"))
                    self.assertFalse(xp_data["ok"])
                    self.assertFalse(xp_data["was_successful"])
                    self.assertEqual(xp_data["counts"]["failed"], 1)
                    self.assertEqual(xp_data["counts"]["unexpected_successes"], 1)

    def test_runner_cleanup_and_class_teardown_errors_never_pass(self) -> None:
        cleanup_src = (
            "import unittest\n"
            "from tests.e2e.lib.workspace import e2e_test\n"
            "@e2e_test(tier=1, area='FA4')\n"
            "class CleanupErrCase(unittest.TestCase):\n"
            "    def test_body_ok_cleanup_boom(self):\n"
            "        def _boom():\n"
            "            raise RuntimeError('cleanup failure')\n"
            "        self.addCleanup(_boom)\n"
        )
        teardown_cls_src = (
            "import unittest\n"
            "from tests.e2e.lib.workspace import e2e_test\n"
            "@e2e_test(tier=1, area='FA4')\n"
            "class TearDownClassErrCase(unittest.TestCase):\n"
            "    @classmethod\n"
            "    def tearDownClass(cls):\n"
            "        raise RuntimeError('tearDownClass boom')\n"
            "    def test_ok(self):\n"
            "        self.assertTrue(True)\n"
        )
        setup_cls_skip_src = (
            "import unittest\n"
            "from tests.e2e.lib.workspace import e2e_test\n"
            "@e2e_test(tier=1, area='FA4')\n"
            "class SetUpClassSkipCase(unittest.TestCase):\n"
            "    @classmethod\n"
            "    def setUpClass(cls):\n"
            "        raise unittest.SkipTest('skipped class')\n"
            "    def test_never_runs(self):\n"
            "        pass\n"
        )
        with TempWorkspace() as ws:
            rep1 = ws.output_dir / "cleanup.json"
            with self._fake_tier1_runner(ws, {"test_cleanup_case.py": cleanup_src}) as mod:
                with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(
                    io.StringIO()
                ):
                    rc1 = mod.main(["--tier", "1", "--json-report", str(rep1)])
                self.assertEqual(rc1, 1)
                d1 = json.loads(rep1.read_text(encoding="utf-8"))
                self.assertEqual([r["status"] for r in d1["records"]], ["ERROR"])

            rep2 = ws.output_dir / "td_class.json"
            with self._fake_tier1_runner(ws, {"test_td_class_case.py": teardown_cls_src}) as mod:
                with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(
                    io.StringIO()
                ):
                    rc2 = mod.main(["--tier", "1", "--json-report", str(rep2)])
                self.assertEqual(rc2, 1)
                d2 = json.loads(rep2.read_text(encoding="utf-8"))
                self.assertFalse(d2["was_successful"])
                self.assertEqual(d2["counts"]["passed"], 1)
                self.assertEqual(d2["counts"]["failed"], 1)

            rep3 = ws.output_dir / "su_skip_class.json"
            with self._fake_tier1_runner(ws, {"test_su_skip_case.py": setup_cls_skip_src}) as mod:
                with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(
                    io.StringIO()
                ):
                    rc3 = mod.main(["--tier", "1", "--json-report", str(rep3)])
                self.assertEqual(rc3, 1)
                d3 = json.loads(rep3.read_text(encoding="utf-8"))
                self.assertEqual([r["status"] for r in d3["records"]], ["FAIL"])

    def test_runner_main_enforces_was_successful_defense_in_depth(self) -> None:
        import tests.e2e.run_e2e as run_e2e_mod

        class BypassInjectCase(unittest.TestCase):
            def test_pass_with_unrecorded_failure(self) -> None:
                pass

            def run(self, result: unittest.TestResult | None = None) -> unittest.TestResult | None:
                assert result is not None
                result.startTest(self)
                result.addSuccess(self)
                result.failures.append((self, "injected raw failure"))
                result.stopTest(self)
                return result

        with TempWorkspace() as ws:
            report_path = ws.output_dir / "defense_in_depth.json"
            orig_discover = run_e2e_mod._discover_self_tests
            run_e2e_mod._discover_self_tests = lambda: unittest.TestSuite(
                [BypassInjectCase("test_pass_with_unrecorded_failure")]
            )
            stdout_buf = io.StringIO()
            try:
                with contextlib.redirect_stdout(stdout_buf), contextlib.redirect_stderr(
                    io.StringIO()
                ):
                    rc = run_e2e_mod.main(["--probe-only", "--json-report", str(report_path)])
                self.assertEqual(rc, 1)
                data = json.loads(report_path.read_text(encoding="utf-8"))
                self.assertFalse(data["ok"])
                self.assertEqual(data["self_tests"]["passed"], 1)
                self.assertEqual(data["self_tests"]["failed"], 0)
                self.assertFalse(data["self_tests"]["was_successful"])
                self.assertIn("=== Unrecorded Failures / Errors ===", stdout_buf.getvalue())
            finally:
                run_e2e_mod._discover_self_tests = orig_discover


class TestRepositoryGuardrails(unittest.TestCase):
    def _run_socket_check_on_tree(self, files: dict[str, str]) -> list[str]:
        import scripts.check_guardrails as check_guardrails

        with TempWorkspace() as ws:
            for rel_path, content in files.items():
                dst = ws.root / rel_path
                dst.parent.mkdir(parents=True, exist_ok=True)
                dst.write_text(content, encoding="utf-8")

            return check_guardrails.check_rust_stubs_and_sockets(repo_root=ws.root)

    def test_guardrail_rejects_tokio_bind_in_nas_feed(self) -> None:
        errors = self._run_socket_check_on_tree(
            {
                "nas-feed/src/main.rs": (
                    "async fn run() {\n"
                    "    let _l = tokio::net::TcpListener::bind(\"0.0.0.0:4882\").await.unwrap();\n"
                    "}\n"
                ),
            }
        )
        self.assertEqual(len(errors), 1, f"Expected 1 socket violation, got: {errors}")
        self.assertIn("[socket] nas-feed/src/main.rs:2", errors[0])

    def test_guardrail_rejects_imported_tokio_bind_inside_cfg_test(self) -> None:
        errors = self._run_socket_check_on_tree(
            {
                "crates/prompt-engine/src/direct_import.rs": (
                    "#[cfg(test)]\n"
                    "mod tests {\n"
                    "    use tokio::net::TcpListener;\n"
                    "    async fn helper() {\n"
                    "        let _l = TcpListener::bind(\"127.0.0.1:0\").await.unwrap();\n"
                    "    }\n"
                    "}\n"
                ),
                "crates/prompt-engine/src/brace_import.rs": (
                    "#[cfg(test)]\n"
                    "mod tests {\n"
                    "    use tokio::net::{\n"
                    "        TcpStream,\n"
                    "        TcpListener,\n"
                    "    };\n"
                    "    async fn helper() {\n"
                    "        let _l = TcpListener::bind(\"127.0.0.1:0\").await.unwrap();\n"
                    "    }\n"
                    "}\n"
                ),
                "crates/prompt-engine/src/module_import.rs": (
                    "#[cfg(test)]\n"
                    "mod tests {\n"
                    "    use tokio::net;\n"
                    "    async fn helper() {\n"
                    "        let _ok = std::net::TcpListener::bind(\"127.0.0.1:0\").unwrap();\n"
                    "        let _bad = net::TcpListener::bind(\"127.0.0.1:0\").await.unwrap();\n"
                    "    }\n"
                    "}\n"
                ),
                "crates/prompt-engine/src/alias_import.rs": (
                    "#[cfg(test)]\n"
                    "mod tests {\n"
                    "    use tokio::net::TcpListener as TokioListener;\n"
                    "    async fn helper() {\n"
                    "        let _bad = TokioListener::bind(\"127.0.0.1:0\").await.unwrap();\n"
                    "    }\n"
                    "}\n"
                ),
            }
        )
        self.assertEqual(len(errors), 4, f"Expected 4 socket violations, got: {errors}")
        self.assertTrue(
            any("[socket] crates/prompt-engine/src/direct_import.rs:5" in e for e in errors),
            errors,
        )
        self.assertTrue(
            any("[socket] crates/prompt-engine/src/brace_import.rs:8" in e for e in errors),
            errors,
        )
        self.assertTrue(
            any("[socket] crates/prompt-engine/src/module_import.rs:6" in e for e in errors),
            errors,
        )
        self.assertTrue(
            any("[socket] crates/prompt-engine/src/alias_import.rs:5" in e for e in errors),
            errors,
        )

    def test_guardrail_accepts_std_nonblocking_from_std_pattern(self) -> None:
        errors = self._run_socket_check_on_tree(
            {
                "nas-feed/src/main.rs": (
                    "use std::net::SocketAddr;\n"
                    "fn bind_safe(addr: SocketAddr) -> std::io::Result<tokio::net::TcpListener> {\n"
                    "    // Avoid tokio::net::TcpListener::bind() on Windows\n"
                    "    let std_listener = std::net::TcpListener::bind(addr)?;\n"
                    "    std_listener.set_nonblocking(true)?;\n"
                    "    tokio::net::TcpListener::from_std(std_listener)\n"
                    "}\n"
                ),
                "crates/prompt-engine/src/safe_test.rs": (
                    "#[cfg(test)]\n"
                    "mod tests {\n"
                    "    use tokio::net::TcpListener;\n"
                    "    async fn helper() -> TcpListener {\n"
                    "        let std_l = std::net::TcpListener::bind(\"127.0.0.1:0\").unwrap();\n"
                    "        std_l.set_nonblocking(true).unwrap();\n"
                    "        TcpListener::from_std(std_l).unwrap()\n"
                    "    }\n"
                    "}\n"
                ),
            }
        )
        self.assertEqual(errors, [], f"Expected zero violations, got: {errors}")

    def test_guardrail_rejects_markdown_link_to_untracked_or_gitignored_file(self) -> None:
        import scripts.check_guardrails as check_guardrails

        with TempWorkspace() as ws:
            repo = ws.root / "repo"
            repo.mkdir(parents=True, exist_ok=True)
            subprocess.run(["git", "init"], cwd=str(repo), check=True, capture_output=True)
            (repo / ".gitignore").write_text("gemini.md\n", encoding="utf-8")
            (repo / "GEMINI.md").write_text("# Local Context\n", encoding="utf-8")
            (repo / "AGENTS.md").write_text(
                "# Agent\n- See [GEMINI.md](./GEMINI.md)\n",
                encoding="utf-8",
            )
            subprocess.run(
                ["git", "add", ".gitignore", "AGENTS.md"],
                cwd=str(repo),
                check=True,
                capture_output=True,
            )

            errors_untracked = check_guardrails.check_markdown_links(repo_root=repo)
            self.assertEqual(
                len(errors_untracked),
                1,
                f"Expected 1 untracked link violation, got: {errors_untracked}",
            )
            self.assertIn("untracked/gitignored repo path", errors_untracked[0])
            self.assertIn("AGENTS.md:2", errors_untracked[0])

            # Un-ignore and stage GEMINI.md -> link check must now pass
            (repo / ".gitignore").write_text("", encoding="utf-8")
            subprocess.run(
                ["git", "add", ".gitignore", "GEMINI.md"],
                cwd=str(repo),
                check=True,
                capture_output=True,
            )
            errors_tracked = check_guardrails.check_markdown_links(repo_root=repo)
            self.assertEqual(
                errors_tracked,
                [],
                f"Expected zero violations after tracking GEMINI.md, got: {errors_tracked}",
            )

    def test_guardrail_rejects_synchronous_open_overlay_inside_gpui_lease(self) -> None:
        import scripts.check_guardrails as check_guardrails

        with TempWorkspace() as ws:
            files = {
                "apps/comfyview-gpui/src/bad_listener.rs": (
                    "fn wire(cx: &mut Context<Self>) {\n"
                    "    let _ = btn.on_click(cx.listener(|this, _, _, _| {\n"
                    "        this.sink.dispatch(ShellViewAction::OpenOverlay(OverlayKind::Taxonomy));\n"
                    "    }));\n"
                    "}\n"
                ),
                "apps/comfyview-gpui/src/bad_update.rs": (
                    "fn handle(panel: &Entity<Panel>, cx: &mut App) {\n"
                    "    panel.update(cx, |this, _| {\n"
                    "        this.sink.dispatch(ShellViewAction::OpenBatchCropFromSingle);\n"
                    "    });\n"
                    "}\n"
                ),
                "apps/comfyview-gpui/src/bad_self_sink_method.rs": (
                    "fn switch_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {\n"
                    "    (self.sink)(ShellViewAction::OpenOverlay(OverlayKind::Taxonomy), window, cx);\n"
                    "}\n"
                ),
                "apps/comfyview-gpui/src/safe_patterns.rs": (
                    "fn safe(sink: ActionSink, cx: &mut Context<Self>) {\n"
                    "    let _ = btn.on_click(move |_, _, _| {\n"
                    "        sink.dispatch(ShellViewAction::OpenOverlay(OverlayKind::Workshop));\n"
                    "    });\n"
                    "    let _ = btn2.on_click(cx.listener(|this, _, window, cx| {\n"
                    "        let sink = this.sink.clone();\n"
                    "        window.defer(cx, move |_, _| {\n"
                    "            sink.dispatch(ShellViewAction::OpenOverlay(OverlayKind::Taxonomy));\n"
                    "        });\n"
                    "    }));\n"
                    "    let _ = btn3.on_click(cx.listener(|this, _, _, _| {\n"
                    "        this.sink.dispatch(ShellViewAction::CopyText(\"ok\".into()));\n"
                    "    }));\n"
                    "}\n"
                    "#[cfg(test)]\n"
                    "mod tests {\n"
                    "    fn test_top_down(app: &Entity<App>, cx: &mut App) {\n"
                    "        app.update(cx, |a, _| {\n"
                    "            a.handle(ShellViewAction::OpenOverlay(OverlayKind::Taxonomy));\n"
                    "        });\n"
                    "    }\n"
                    "}\n"
                ),
                "apps/comfyview-gpui/src/safe_inner_cfg_test.rs": (
                    "#![cfg(test)]\n"
                    "fn test_top_down_inner(app: &Entity<App>, cx: &mut App) {\n"
                    "    app.update(cx, |a, _| {\n"
                    "        a.handle(ShellViewAction::OpenOverlay(OverlayKind::Taxonomy));\n"
                    "    });\n"
                    "}\n"
                ),
            }
            for rel_path, content in files.items():
                dst = ws.root / rel_path
                dst.parent.mkdir(parents=True, exist_ok=True)
                dst.write_text(content, encoding="utf-8")

            errors = check_guardrails.check_gpui_lease_hazards(repo_root=ws.root)
            self.assertEqual(len(errors), 3, f"Expected 3 GPUI lease violations, got: {errors}")
            self.assertTrue(
                any("bad_listener.rs:3" in e and "OpenOverlay" in e for e in errors),
                errors,
            )
            self.assertTrue(
                any("bad_update.rs:3" in e and "OpenBatchCropFromSingle" in e for e in errors),
                errors,
            )
            self.assertTrue(
                any("bad_self_sink_method.rs:2" in e and "OpenOverlay" in e for e in errors),
                errors,
            )

    def test_run_e2e_cleans_ephemeral_target_test_e2e_unless_keep_target(self) -> None:
        import tests.e2e.run_e2e as run_e2e_mod

        with TempWorkspace() as ws:
            ephemeral = ws.root / "target_test_e2e"
            (ephemeral / "debug").mkdir(parents=True, exist_ok=True)
            (ephemeral / "debug" / "stub.bin").write_bytes(b"ephemeral")

            orig_repo_root = run_e2e_mod.REPO_ROOT
            orig_override = run_e2e_mod._CALLER_HAD_TARGET_OVERRIDE
            old_td = os.environ.pop("COMFYVIEW_E2E_CARGO_TARGET_DIR", None)
            old_keep = os.environ.pop("COMFYVIEW_E2E_KEEP_TARGET", None)
            run_e2e_mod.REPO_ROOT = ws.root
            run_e2e_mod._CALLER_HAD_TARGET_OVERRIDE = False
            try:
                # keep_target=True preserves target_test_e2e
                run_e2e_mod._cleanup_ephemeral_target_dir(keep_target=True)
                self.assertTrue(ephemeral.exists())

                # Default keep_target=False deletes target_test_e2e
                run_e2e_mod._cleanup_ephemeral_target_dir(keep_target=False)
                self.assertFalse(ephemeral.exists())
            finally:
                run_e2e_mod.REPO_ROOT = orig_repo_root
                run_e2e_mod._CALLER_HAD_TARGET_OVERRIDE = orig_override
                if old_td is not None:
                    os.environ["COMFYVIEW_E2E_CARGO_TARGET_DIR"] = old_td
                if old_keep is not None:
                    os.environ["COMFYVIEW_E2E_KEEP_TARGET"] = old_keep

    def test_guardrail_rejects_python_syntax_warning_and_syntax_error(self) -> None:
        import scripts.check_guardrails as check_guardrails

        with TempWorkspace() as ws:
            files = {
                "tools/v3/bad_escape.py": '"""Run E:\\ComfyUI\\python.exe"""\nx = 1\n',
                "scripts/bad_syntax.py": "def broken(:\n    pass\n",
                "tests/e2e/clean_raw.py": 'r"""Run E:\\ComfyUI\\python.exe"""\nx = 1\n',
            }
            for rel_path, content in files.items():
                dst = ws.root / rel_path
                dst.parent.mkdir(parents=True, exist_ok=True)
                dst.write_text(content, encoding="utf-8")

            errors = check_guardrails.check_python_ast(repo_root=ws.root)
            self.assertEqual(len(errors), 2, f"Expected 2 Python AST violations, got: {errors}")
            self.assertTrue(
                any("tools/v3/bad_escape.py" in e and "SyntaxWarning" in e for e in errors),
                errors,
            )
            self.assertTrue(
                any("scripts/bad_syntax.py" in e for e in errors),
                errors,
            )
            self.assertFalse(
                any("clean_raw.py" in e for e in errors),
                errors,
            )

    def test_guardrail_rejects_release_version_bump_without_cargo_lock(self) -> None:
        import scripts.check_guardrails as check_guardrails

        with TempWorkspace() as ws:
            rel_wf = ws.root / ".github" / "workflows" / "release.yml"
            rel_wf.parent.mkdir(parents=True, exist_ok=True)
            rel_wf.write_text(
                'file_pattern: "apps/comfyview-gpui/Cargo.toml"\n'
                "run: cargo build --release -p comfyview-gpui --locked\n",
                encoding="utf-8",
            )
            bad_errs = check_guardrails.check_entry_configs(repo_root=ws.root)
            self.assertEqual(len(bad_errs), 1, f"Expected 1 lockfile config violation, got: {bad_errs}")
            self.assertIn("Cargo.lock", bad_errs[0])

            rel_wf.write_text(
                'file_pattern: "apps/comfyview-gpui/Cargo.toml Cargo.lock"\n'
                "run: cargo build --release -p comfyview-gpui --locked\n",
                encoding="utf-8",
            )
            ok_errs = check_guardrails.check_entry_configs(repo_root=ws.root)
            self.assertEqual(ok_errs, [], f"Expected zero violations, got: {ok_errs}")


if __name__ == "__main__":
    unittest.main()
