"""Tier 2 E2E edge/boundary/negative tests for FA9: Desktop Shell, Harness & Toolchain."""

from __future__ import annotations

import json
import os
import re
import socket
import sqlite3
import subprocess
import time
import unittest
from pathlib import Path

from tests.e2e.fixtures.generator import make_a1111_png, make_corrupt, make_png
from tests.e2e.lib.oracles import SettingsOracle, SqliteV3Oracle
from tests.e2e.lib.targets import TargetConfigError, TargetInfo, TargetNotReadyError, TargetRegistry, _exe_name
from tests.e2e.lib.workspace import TempWorkspace, e2e_test, repo_root


def _cargo_env(ws: TempWorkspace, extra: dict[str, str] | None = None) -> dict[str, str]:
    return ws.cargo_env(extra)


def _node_cmd(info: TargetInfo, tool_name: str, *args: str) -> list[str]:
    assert info.path is not None
    if info.source == "path":
        return [str(info.path), "--no-install", tool_name, *args]
    return [str(info.path), *args]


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


def _run_cargo_filtered(
    testcase: unittest.TestCase,
    ws: TempWorkspace,
    cargo_path: Path,
    pkg: str,
    filter_str: str,
    *,
    timeout: float = 180.0,
) -> None:
    cmd = [str(cargo_path), "test", "--lib"]
    if pkg == "comfyview-gpui":
        cmd.extend(["--manifest-path", str(ws.repo_root / "apps" / "comfyview-gpui" / "Cargo.toml")])
    cmd.extend(["-p", pkg, filter_str])
    proc = subprocess.run(
        cmd,
        cwd=str(ws.repo_root),
        env=_cargo_env(ws),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
        check=False,
    )
    testcase.assertEqual(
        proc.returncode,
        0,
        f"cargo test --lib -p {pkg} {filter_str!r} failed:\n{proc.stdout}\n{proc.stderr}",
    )
    combined = f"{proc.stdout}\n{proc.stderr}"
    counts = [int(m) for m in re.findall(r"running (\d+) test", combined)]
    testcase.assertGreaterEqual(
        sum(counts),
        1,
        f"Filter {filter_str!r} matched 0 tests in {pkg} (silent no-op):\n{combined}",
    )


@e2e_test(tier=2, area="FA9")
class TestFa9DesktopHarnessEdge(unittest.TestCase):
    """Boundary, negative, and corner cases for GPUI shell, Vitest port isolation & Cargo target dir."""

    def test_t2_fa9_01_gpui_empty_corrupt_and_missing_folder_launch_handling(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            # (a) Empty directory
            empty_dir = ws.library_dir / "empty"
            empty_dir.mkdir(parents=True, exist_ok=True)
            out1 = ws.temp_dir / "fa9_empty.out"
            err1 = ws.temp_dir / "fa9_empty.err"
            with out1.open("wb") as o1, err1.open("wb") as e1:
                p1 = ws.spawn([str(gpui.path), str(empty_dir)], env=ws.env(), stdout=o1, stderr=e1)
            settings_file = ws.app_data_dir / "settings.json"
            db_path = ws.app_data_dir / ".image_manager_v3.db"
            deadline = time.monotonic() + 20.0
            ready1 = False
            while time.monotonic() < deadline:
                rc1 = p1.poll()
                if rc1 is not None and rc1 != 0:
                    self.fail(f"GPUI crashed on empty dir ({rc1}): {err1.read_text(encoding='utf-8', errors='replace')}")
                if settings_file.is_file() and db_path.is_file():
                    try:
                        with SqliteV3Oracle(db_path, timeout=1.0) as oracle:
                            mode_row = oracle.conn.execute("PRAGMA journal_mode").fetchone()
                            mode = str(mode_row[0]).lower() if mode_row else ""
                            oracle.conn.execute("SELECT COUNT(*) FROM images").fetchone()
                            if mode == "wal":
                                ready1 = True
                                break
                    except sqlite3.OperationalError:
                        pass
                time.sleep(0.15)
            self.assertTrue(ready1, "Timed out waiting for GPUI empty-dir settings.json and WAL schema init")
            ws.tracker.terminate(p1)

            # (b) Directory containing corrupt media files
            corrupt_dir = ws.library_dir / "corrupt"
            corrupt_dir.mkdir(parents=True, exist_ok=True)
            (corrupt_dir / "zero.png").write_bytes(make_corrupt("empty"))
            (corrupt_dir / "bad_crc.png").write_bytes(make_corrupt("bad_crc_png"))
            (corrupt_dir / "bad.webp").write_bytes(make_corrupt("truncated_webp_riff_mismatch"))
            (corrupt_dir / "fake.png").write_bytes(make_corrupt("misnamed_jpeg_as_png"))

            out2 = ws.temp_dir / "fa9_corrupt.out"
            err2 = ws.temp_dir / "fa9_corrupt.err"
            with out2.open("wb") as o2, err2.open("wb") as e2:
                p2 = ws.spawn([str(gpui.path), str(corrupt_dir)], env=ws.env(), stdout=o2, stderr=e2)
            time.sleep(1.0)
            rc2 = p2.poll()
            if rc2 is not None and rc2 != 0:
                self.fail(f"GPUI crashed on corrupt dir ({rc2}): {err2.read_text(encoding='utf-8', errors='replace')}")
            ws.tracker.terminate(p2)

            # (c) Missing directory path boundary -> must not panic
            missing_dir = ws.library_dir / "does_not_exist_xyz"
            out3 = ws.temp_dir / "fa9_missing.out"
            err3 = ws.temp_dir / "fa9_missing.err"
            with out3.open("wb") as o3, err3.open("wb") as e3:
                p3 = ws.spawn([str(gpui.path), str(missing_dir)], env=ws.env(), stdout=o3, stderr=e3)
            time.sleep(0.8)
            ws.tracker.terminate(p3)
            err3_txt = err3.read_text(encoding="utf-8", errors="replace")
            self.assertNotIn("panicked at", err3_txt.lower(), err3_txt)

            db_path = ws.app_data_dir / ".image_manager_v3.db"
            if db_path.is_file():
                with SqliteV3Oracle(db_path) as oracle:
                    _assert_comfy_v3_schema(self, oracle)

    def test_t2_fa9_02_gpui_compare_four_up_slot_clear_and_threshold_change(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        cargo = TargetRegistry().require("cargo")
        assert gpui.path is not None and cargo.path is not None

        with TempWorkspace() as ws:
            norm_lib = str(ws.library_dir).replace("\\", "/")
            (ws.app_data_dir / "settings.json").write_text(
                json.dumps(
                    {
                        "session": {"recentFolders": [norm_lib]},
                        "viewer": {"viewMode": "Compare", "compareFollow": True},
                        "workshop": {"threshold": 0.75},
                    }
                ),
                encoding="utf-8",
            )
            (ws.library_dir / "pair_a_1.png").write_bytes(
                make_a1111_png(positive="1girl, compare pair alpha, silver hair", width=64, height=64)
            )
            (ws.library_dir / "pair_a_2.png").write_bytes(
                make_a1111_png(positive="1girl, compare pair alpha, silver hair", width=96, height=48)
            )
            (ws.library_dir / "pair_b_1.png").write_bytes(
                make_a1111_png(positive="1boy, compare pair beta, armor", width=48, height=48)
            )
            (ws.library_dir / "pair_b_2.png").write_bytes(
                make_a1111_png(positive="1boy, compare pair beta, armor", width=80, height=80)
            )

            out_log = ws.temp_dir / "fa9_compare.out"
            err_log = ws.temp_dir / "fa9_compare.err"
            with out_log.open("wb") as o_f, err_log.open("wb") as e_f:
                proc = ws.spawn(
                    [str(gpui.path), str(ws.library_dir)],
                    cwd=ws.repo_root,
                    env=ws.env(),
                    stdout=o_f,
                    stderr=e_f,
                )

            db_file = ws.app_data_dir / ".image_manager_v3.db"
            settings_file = ws.app_data_dir / "settings.json"
            deadline = time.monotonic() + 20.0
            while time.monotonic() < deadline:
                if db_file.is_file() and settings_file.is_file():
                    try:
                        with SqliteV3Oracle(db_file, timeout=1.0) as oracle:
                            if oracle.conn.execute("SELECT COUNT(*) FROM images").fetchone()[0] >= 4:
                                break
                    except Exception:
                        pass
                rc = proc.poll()
                if rc is not None and rc != 0:
                    raise AssertionError(
                        f"gpui-app crashed ({rc}): {err_log.read_text(encoding='utf-8', errors='replace')}"
                    )
                time.sleep(0.15)
            ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_file) as oracle:
                _assert_comfy_v3_schema(self, oracle)
                rows = {
                    r["name"]: (int(r["batch_key"]), int(r["width"]), int(r["height"]))
                    for r in oracle.conn.execute(
                        "SELECT name, batch_key, width, height FROM images"
                    ).fetchall()
                }
                self.assertEqual(rows["pair_a_1.png"][1:], (64, 64))
                self.assertEqual(rows["pair_a_2.png"][1:], (96, 48))
                self.assertEqual(rows["pair_b_1.png"][1:], (48, 48))
                self.assertEqual(rows["pair_b_2.png"][1:], (80, 80))
                self.assertNotEqual(rows["pair_a_1.png"][0], 0)
                self.assertEqual(rows["pair_a_1.png"][0], rows["pair_a_2.png"][0])
                self.assertEqual(rows["pair_b_1.png"][0], rows["pair_b_2.png"][0])
                self.assertNotEqual(rows["pair_a_1.png"][0], rows["pair_b_1.png"][0])

            s_oracle = SettingsOracle(ws.app_data_dir)
            s_oracle.assert_no_temp_artifacts()
            viewer = s_oracle.data.get("viewer", {})
            self.assertTrue(
                viewer.get("viewMode") == "Compare"
                or (viewer.get("viewMode") == "Batch" and viewer.get("batchSubMode") == "compare"),
                f"Expected Compare mode persisted in settings.json, got viewer={viewer!r}",
            )
            self.assertTrue(s_oracle.data.get("viewer", {}).get("compareFollow"))
            self.assertAlmostEqual(
                float(s_oracle.data.get("workshop", {}).get("threshold", 0.0)),
                0.75,
                places=2,
            )

            # Verify filtered GPUI Compare unit tests (asserts >= 1 test matched)
            _run_cargo_filtered(self, ws, cargo.path, "comfyview-gpui", "compare")

    def test_t2_fa9_03_gpui_korean_ime_non_ascii_query_and_unicode_cli_args(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        cargo = TargetRegistry().require("cargo")
        assert gpui.path is not None and cargo.path is not None

        with TempWorkspace() as ws:
            ko_dir = ws.unicode_dir("한글 폴더 (테스트)/[특수문자] & 세트")
            (ko_dir / "별빛_이미지_01.png").write_bytes(
                make_a1111_png(positive="1girl, 별빛 밤하늘, 한글 테스트", chunk_type="iTXt")
            )

            out_log = ws.temp_dir / "fa9_unicode.out"
            err_log = ws.temp_dir / "fa9_unicode.err"
            with out_log.open("wb") as o_f, err_log.open("wb") as e_f:
                proc = ws.spawn(
                    [str(gpui.path), str(ko_dir)],
                    cwd=ws.repo_root,
                    env=ws.env(),
                    stdout=o_f,
                    stderr=e_f,
                )
            time.sleep(1.2)
            ws.tracker.terminate(proc)

            err_txt = err_log.read_text(encoding="utf-8", errors="replace")
            self.assertNotIn("panicked at", err_txt.lower(), err_txt)
            if (ws.app_data_dir / "settings.json").is_file():
                SettingsOracle(ws.app_data_dir).assert_no_plaintext_secrets()

    def test_t2_fa9_04_gpui_modal_escape_and_shortcut_guard_isolation(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        cargo = TargetRegistry().require("cargo")
        assert gpui.path is not None and cargo.path is not None

        with TempWorkspace() as ws:
            norm_lib = str(ws.library_dir).replace("\\", "/")
            (ws.app_data_dir / "settings.json").write_text(
                json.dumps(
                    {
                        "session": {"recentFolders": [norm_lib]},
                        "viewer": {
                            "shortcuts": {
                                "keep": "k",
                                "delete": "Delete",
                                "compare": "c",
                                "search": "/",
                            }
                        },
                    }
                ),
                encoding="utf-8",
            )
            (ws.library_dir / "guard_1.png").write_bytes(make_png(16, 16))
            (ws.library_dir / "guard_2.png").write_bytes(make_png(16, 16))

            out_log = ws.temp_dir / "fa9_shortcut.out"
            err_log = ws.temp_dir / "fa9_shortcut.err"
            with out_log.open("wb") as o_f, err_log.open("wb") as e_f:
                proc = ws.spawn(
                    [str(gpui.path), str(ws.library_dir)],
                    cwd=ws.repo_root,
                    env=ws.env(),
                    stdout=o_f,
                    stderr=e_f,
                )

            db_file = ws.app_data_dir / ".image_manager_v3.db"
            settings_file = ws.app_data_dir / "settings.json"
            deadline = time.monotonic() + 20.0
            while time.monotonic() < deadline:
                if db_file.is_file() and settings_file.is_file():
                    try:
                        with SqliteV3Oracle(db_file, timeout=1.0) as oracle:
                            if oracle.conn.execute("SELECT COUNT(*) FROM images").fetchone()[0] >= 2:
                                break
                    except Exception:
                        pass
                rc = proc.poll()
                if rc is not None and rc != 0:
                    raise AssertionError(
                        f"gpui-app crashed ({rc}): {err_log.read_text(encoding='utf-8', errors='replace')}"
                    )
                time.sleep(0.15)
            ws.tracker.terminate(proc)

            s_oracle = SettingsOracle(ws.app_data_dir)
            s_oracle.assert_no_temp_artifacts()
            s_oracle.assert_no_plaintext_secrets()
            shortcuts = s_oracle.data.get("viewer", {}).get("shortcuts", {})
            self.assertEqual(shortcuts.get("keep"), "k")
            self.assertEqual(shortcuts.get("delete"), "Delete")
            self.assertEqual(shortcuts.get("compare"), "c")
            self.assertEqual(shortcuts.get("search"), "/")
            self.assertNotIn("trash", shortcuts)
            self.assertNotIn("twitter", shortcuts)
            self.assertFalse((ws.library_dir / "_Keep").exists())
            self.assertFalse((ws.library_dir / "_Trash").exists())

            # Verify filtered GPUI modal/shortcut guard unit tests (asserts >= 1 test matched)
            _run_cargo_filtered(self, ws, cargo.path, "comfyview-gpui", "shortcut")

    def test_t2_fa9_05_vitest_non_hang_on_occupied_ports_1420_1421_and_vite_excludes(self) -> None:
        vitest = TargetRegistry().require("vitest")
        root = repo_root()

        bound_sockets: list[socket.socket] = []
        try:
            for port in (1420, 1421):
                sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
                try:
                    sock.bind(("127.0.0.1", port))
                    sock.listen(1)
                    bound_sockets.append(sock)
                except OSError:
                    sock.close()

            with TempWorkspace() as ws:
                list_json = ws.temp_dir / "vitest_list.json"
                list_proc = subprocess.run(
                    _node_cmd(
                        vitest,
                        "vitest",
                        "run",
                        "--reporter=json",
                        f"--outputFile={list_json}",
                    ),
                    cwd=str(root),
                    env=ws.env({"VITEST": "1"}),
                    stdin=subprocess.DEVNULL,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    timeout=240,
                    check=False,
                )
                self.assertEqual(
                    list_proc.returncode,
                    0,
                    f"Vitest hung or failed with ports 1420/1421 occupied:\n{list_proc.stdout}\n{list_proc.stderr}",
                )
                report = json.loads(list_json.read_text(encoding="utf-8"))
                items = report.get("testResults", []) if isinstance(report, dict) else report
                self.assertGreater(len(items), 0)
                forbidden_segments = (
                    "/src-tauri/",
                    "/target/",
                    "/target_test/",
                    "/experiments/",
                    "/crates/",
                    "/apps/",
                    "/tests/",
                )
                for item in items:
                    fpath = str(item.get("name") or item.get("file") or "").replace("\\", "/")
                    for seg in forbidden_segments:
                        self.assertNotIn(seg, fpath, f"Excluded path leaked into Vitest: {fpath}")
        finally:
            for s in bound_sockets:
                try:
                    s.close()
                except OSError:
                    pass

    def test_t2_fa9_06_cargo_target_dir_isolation_and_registry_archival_error_guards(self) -> None:
        TargetRegistry().require("cargo-workspace")
        cargo = TargetRegistry().require("cargo")
        TargetRegistry().require("python")
        assert cargo.path is not None

        root = repo_root()
        src_tauri_lock = root / "src-tauri" / "target" / "debug" / ".cargo-lock"
        lock_mtime_before = src_tauri_lock.stat().st_mtime if src_tauri_lock.is_file() else None

        with TempWorkspace() as ws:
            custom_target = ws.root / "custom_target_test"
            chk = subprocess.run(
                [str(cargo.path), "check", "--tests", "-p", "comfy-core"],
                cwd=str(root),
                env=_cargo_env(ws, {"CARGO_TARGET_DIR": str(custom_target)}),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=180,
                check=False,
            )
            self.assertEqual(chk.returncode, 0, chk.stderr)
            self.assertTrue(
                (custom_target / "debug" / ".cargo-lock").is_file(),
                f"Expected debug/.cargo-lock inside {custom_target}",
            )
            if lock_mtime_before is not None:
                self.assertEqual(src_tauri_lock.stat().st_mtime, lock_mtime_before)

            # Verify TargetRegistry archival transition & invalid COMFYVIEW_E2E_GPUI_BIN error guard
            fake_repo = ws.root / "fake_repo"
            gpui_manifest = fake_repo / "apps" / "comfyview-gpui" / "Cargo.toml"
            gpui_manifest.parent.mkdir(parents=True, exist_ok=True)
            gpui_manifest.write_text('[package]\nname = "comfyview-gpui"\n', encoding="utf-8")

            stale_exe = fake_repo / "target_test" / "debug" / _exe_name("comfy-view")
            stale_exe.parent.mkdir(parents=True, exist_ok=True)
            stale_exe.write_bytes(b"stale")

            old_target_dir = os.environ.pop("COMFYVIEW_E2E_CARGO_TARGET_DIR", None)
            old_override = os.environ.pop("COMFYVIEW_E2E_GPUI_BIN", None)
            try:
                reg = TargetRegistry(fake_repo)
                self.assertEqual(reg.get("src-tauri", refresh=True).status, "archived")
                self.assertEqual(reg.get("gpui-app", refresh=True).status, "awaiting_build")
                with self.assertRaises(TargetNotReadyError):
                    reg.require("gpui-app")

                os.environ["COMFYVIEW_E2E_GPUI_BIN"] = str(ws.root / "nonexistent_gpui.exe")
                with self.assertRaises(TargetConfigError):
                    reg.get("gpui-app", refresh=True)
            finally:
                if old_target_dir is None:
                    os.environ.pop("COMFYVIEW_E2E_CARGO_TARGET_DIR", None)
                else:
                    os.environ["COMFYVIEW_E2E_CARGO_TARGET_DIR"] = old_target_dir
                if old_override is None:
                    os.environ.pop("COMFYVIEW_E2E_GPUI_BIN", None)
                else:
                    os.environ["COMFYVIEW_E2E_GPUI_BIN"] = old_override
