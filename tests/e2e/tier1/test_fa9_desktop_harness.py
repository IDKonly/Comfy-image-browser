"""Tier 1 E2E tests for FA9: Desktop App Shell, 4 Views, Native PoC/Runtime, Harness & Scripts."""

from __future__ import annotations

import json
import os
import re
import sqlite3
import subprocess
import time
import unittest
from pathlib import Path

from tests.e2e.fixtures.generator import make_a1111_png, make_comfy_png
from tests.e2e.lib.oracles import SettingsOracle, SqliteV3Oracle
from tests.e2e.lib.targets import TargetInfo, TargetRegistry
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


@e2e_test(tier=1, area="FA9")
class TestFa9DesktopHarness(unittest.TestCase):
    """Happy-path opaque-box tests for Phase 0 workspace/Vitest/tsc and Phase 2 GPUI desktop."""

    def test_t1_fa9_01_cargo_workspace_members_and_lib_tests(self) -> None:
        ws_target = TargetRegistry().require("cargo-workspace")
        cargo = TargetRegistry().require("cargo")
        assert ws_target.path is not None and cargo.path is not None

        root = repo_root()
        cargo_toml = (root / "Cargo.toml").read_text(encoding="utf-8")
        self.assertIn("[workspace]", cargo_toml)
        for member in ("crates/comfy-core", "crates/prompt-engine", "crates/mobile-core", "nas-feed"):
            self.assertIn(member, cargo_toml)
        self.assertIn("experiments/preference-lab", cargo_toml)

        with TempWorkspace() as ws:
            meta_proc = subprocess.run(
                [str(cargo.path), "metadata", "--no-deps", "--format-version", "1"],
                cwd=str(root),
                env=_cargo_env(ws),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=60,
                check=False,
            )
            self.assertEqual(meta_proc.returncode, 0, meta_proc.stderr)
            meta = json.loads(meta_proc.stdout)
            pkg_names = {pkg["name"] for pkg in meta.get("packages", [])}
            self.assertTrue(
                {"comfy-core", "prompt-engine", "mobile-core", "nas-feed"}.issubset(pkg_names),
                f"Missing workspace members in {pkg_names}",
            )
            self.assertNotIn("preference-lab", pkg_names)

            test_proc = subprocess.run(
                [
                    str(cargo.path),
                    "test",
                    "--lib",
                    "-p",
                    "comfy-core",
                    "-p",
                    "prompt-engine",
                    "-p",
                    "mobile-core",
                ],
                cwd=str(root),
                env=_cargo_env(ws),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=300,
                check=False,
            )
            self.assertEqual(
                test_proc.returncode,
                0,
                f"Workspace lib tests failed:\n{test_proc.stdout}\n{test_proc.stderr}",
            )

    def test_t1_fa9_02_vite_tsc_and_vitest_standalone_pass(self) -> None:
        tsc = TargetRegistry().require("tsc")
        vitest = TargetRegistry().require("vitest")
        root = repo_root()

        with TempWorkspace() as ws:
            tsc_proc = subprocess.run(
                _node_cmd(tsc, "tsc", "--noEmit"),
                cwd=str(root),
                env=_cargo_env(ws),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=90,
                check=False,
            )
            self.assertEqual(
                tsc_proc.returncode,
                0,
                f"tsc --noEmit failed:\n{tsc_proc.stdout}\n{tsc_proc.stderr}",
            )

            vitest_proc = subprocess.run(
                _node_cmd(vitest, "vitest", "run"),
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
                vitest_proc.returncode,
                0,
                f"vitest run failed:\n{vitest_proc.stdout}\n{vitest_proc.stderr}",
            )
            combined = vitest_proc.stdout + "\n" + vitest_proc.stderr
            self.assertIn("Test Files", combined)
            self.assertIn("passed", combined)

    def test_t1_fa9_03_phase0_experiments_isolation_and_deprecations_removed(self) -> None:
        TargetRegistry().require("cargo-workspace")
        root = repo_root()

        # Verify isolated experimental assets live under experiments/
        self.assertTrue((root / "experiments" / "preference-lab" / "Cargo.toml").is_file())
        self.assertTrue((root / "experiments" / "autoloop").is_dir())
        self.assertTrue((root / "experiments" / "multicast").is_dir())
        exp_py = list((root / "experiments" / "py").glob("*.py"))
        self.assertGreaterEqual(len(exp_py), 20, f"Expected >=20 experiments/py scripts, got {len(exp_py)}")

        # Verify removed Twitter / Generator / lab paths are absent from active trees
        removed_paths = [
            root / "src-tauri" / "src" / "twitter.rs",
            root / "src-tauri" / "src" / "preference_lab.rs",
            root / "src-tauri" / "src" / "preference_lab.html",
            root / "src-tauri" / "src" / "lab_cli.rs",
            root / "src-tauri" / "src" / "bin" / "preference-lab.rs",
            root / "preference-lab.bat",
            root / "src" / "components" / "GeneratorPanel.tsx",
            root / "src" / "utils" / "promptGenerator.ts",
            root / "tools" / "autoloop",
            root / "tools" / "multicast",
        ]
        for p in removed_paths:
            self.assertFalse(p.exists(), f"Deprecated path still present: {p}")

        self.assertEqual(list((root / "src-tauri" / "src").glob("*.py")), [])

        # Ensure no active TypeScript file imports GeneratorPanel or promptGenerator
        for ts_file in (root / "src").rglob("*.ts*"):
            txt = ts_file.read_text(encoding="utf-8", errors="replace")
            self.assertNotIn("GeneratorPanel", txt, f"GeneratorPanel ref in {ts_file}")
            self.assertNotIn("promptGenerator", txt, f"promptGenerator ref in {ts_file}")

    def test_t1_fa9_04_gpui_launch_isolated_appdata_and_four_views(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        cargo = TargetRegistry().require("cargo")
        assert gpui.path is not None and cargo.path is not None

        with TempWorkspace() as ws:
            (ws.library_dir / "view_01.png").write_bytes(make_a1111_png(positive="1girl, view one"))
            (ws.library_dir / "view_02.png").write_bytes(make_comfy_png(positive="1girl, view one"))

            out_log = ws.temp_dir / "gpui_fa9_04_out.log"
            err_log = ws.temp_dir / "gpui_fa9_04_err.log"
            with out_log.open("wb") as out_f, err_log.open("wb") as err_f:
                proc = ws.spawn(
                    [str(gpui.path), str(ws.library_dir)],
                    cwd=ws.repo_root,
                    env=ws.env(),
                    stdout=out_f,
                    stderr=err_f,
                )

            deadline = time.monotonic() + 25.0
            settings_file = ws.app_data_dir / "settings.json"
            db_file = ws.app_data_dir / ".image_manager_v3.db"
            ready = False
            while time.monotonic() < deadline:
                rc = proc.poll()
                if rc is not None and rc != 0:
                    raise AssertionError(
                        f"gpui-app crashed ({rc}): {err_log.read_text(encoding='utf-8', errors='replace')}"
                    )
                if settings_file.is_file() and db_file.is_file():
                    try:
                        with SqliteV3Oracle(db_file, timeout=1.0) as oracle:
                            mode_row = oracle.conn.execute("PRAGMA journal_mode").fetchone()
                            mode = str(mode_row[0]).lower() if mode_row else ""
                            cnt = oracle.conn.execute("SELECT COUNT(*) FROM images").fetchone()[0]
                            if mode == "wal" and cnt >= 2:
                                ready = True
                                break
                    except sqlite3.OperationalError:
                        pass
                time.sleep(0.15)

            self.assertTrue(settings_file.is_file(), "GPUI app failed to write isolated settings.json")
            self.assertTrue(db_file.is_file(), "GPUI app failed to initialize .image_manager_v3.db")
            self.assertTrue(ready, "Timed out waiting for SQLite WAL mode and >= 2 indexed images")
            ws.tracker.terminate(proc)

            SettingsOracle(ws.app_data_dir).assert_no_temp_artifacts()
            with SqliteV3Oracle(db_file) as oracle:
                _assert_comfy_v3_schema(self, oracle)

            # Verify filtered GPUI unit tests for 4 top-level views (Single/Batch/Triage/Compare)
            _run_cargo_filtered(self, ws, cargo.path, "comfyview-gpui", "view")

    def test_t1_fa9_05_gpui_native_dialogs_and_rfd_ole_integration(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        cargo = TargetRegistry().require("cargo")
        assert gpui.path is not None and cargo.path is not None

        with TempWorkspace() as ws:
            norm_lib = str(ws.library_dir).replace("\\", "/")
            (ws.library_dir / "dlg_01.png").write_bytes(make_a1111_png(positive="1girl, dialog test"))
            (ws.app_data_dir / "settings.json").write_text(
                json.dumps(
                    {
                        "session": {"folderPath": norm_lib, "recentFolders": [norm_lib]},
                        "nas": {
                            "url": "http://127.0.0.1:4882",
                            "localRoot": norm_lib,
                            "remoteRoot": "/nas/img",
                            "deleteLocal": False,
                        },
                        "mobileServer": {
                            "enabled": False,
                            "port": 4882,
                            "localOnly": True,
                            "authorizedFolders": [norm_lib],
                        },
                        "batchCrop": {
                            "recentGrids": [[2, 2]],
                            "recentRatios": [[3, 4]],
                        },
                    }
                ),
                encoding="utf-8",
            )

            out_log = ws.temp_dir / "gpui_fa9_05_out.log"
            err_log = ws.temp_dir / "gpui_fa9_05_err.log"
            with out_log.open("wb") as out_f, err_log.open("wb") as err_f:
                proc = ws.spawn(
                    [str(gpui.path), str(ws.library_dir)],
                    cwd=ws.repo_root,
                    env=ws.env(),
                    stdout=out_f,
                    stderr=err_f,
                )

            settings_file = ws.app_data_dir / "settings.json"
            db_file = ws.app_data_dir / ".image_manager_v3.db"
            deadline = time.monotonic() + 20.0
            while time.monotonic() < deadline:
                if settings_file.is_file() and db_file.is_file():
                    break
                rc = proc.poll()
                if rc is not None and rc != 0:
                    raise AssertionError(
                        f"gpui-app crashed ({rc}): {err_log.read_text(encoding='utf-8', errors='replace')}"
                    )
                time.sleep(0.15)
            ws.tracker.terminate(proc)

            oracle = SettingsOracle(ws.app_data_dir)
            oracle.assert_no_temp_artifacts()
            oracle.assert_no_plaintext_secrets()
            self.assertIn(norm_lib, oracle.data.get("session", {}).get("recentFolders", []))
            self.assertEqual(oracle.data.get("nas", {}).get("url"), "http://127.0.0.1:4882")
            self.assertEqual(oracle.data.get("nas", {}).get("remoteRoot"), "/nas/img")
            self.assertEqual(oracle.data.get("batchCrop", {}).get("recentGrids"), [[2, 2]])
            self.assertEqual(oracle.data.get("batchCrop", {}).get("recentRatios"), [[3, 4]])
            self.assertIn(norm_lib, oracle.data.get("mobileServer", {}).get("authorizedFolders", []))

            # Verify filtered GPUI dialog/rfd/OLE unit tests (asserts >= 1 test matched)
            _run_cargo_filtered(self, ws, cargo.path, "comfyview-gpui", "dialog")

    def test_t1_fa9_06_gpui_poc_five_probes_and_v3_artifacts(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        cargo = TargetRegistry().require("cargo")
        assert gpui.path is not None and cargo.path is not None

        with TempWorkspace() as ws:
            ko_dir = ws.unicode_dir("한글_포크_라이브러리/별빛")
            (ko_dir / "poc_01.png").write_bytes(
                make_a1111_png(positive="1girl, 별빛, SelectableText PoC", chunk_type="iTXt")
            )

            out_log = ws.temp_dir / "gpui_poc_out.log"
            err_log = ws.temp_dir / "gpui_poc_err.log"
            with out_log.open("wb") as out_f, err_log.open("wb") as err_f:
                proc = ws.spawn(
                    [str(gpui.path), str(ko_dir)],
                    cwd=ws.repo_root,
                    env=ws.env(),
                    stdout=out_f,
                    stderr=err_f,
                )

            db_file = ws.app_data_dir / ".image_manager_v3.db"
            settings_file = ws.app_data_dir / "settings.json"
            deadline = time.monotonic() + 20.0
            while time.monotonic() < deadline:
                if db_file.is_file() and settings_file.is_file():
                    try:
                        with SqliteV3Oracle(db_file, timeout=1.0) as oracle:
                            if oracle.conn.execute("SELECT COUNT(*) FROM images").fetchone()[0] >= 1:
                                break
                    except Exception:
                        pass
                time.sleep(0.15)
            ws.tracker.terminate(proc)

            SettingsOracle(ws.app_data_dir).assert_no_plaintext_secrets()
            with SqliteV3Oracle(db_file) as oracle:
                _assert_comfy_v3_schema(self, oracle)
                oracle.assert_normalized_paths()

            # Verify filtered GPUI PoC probe tests (asserts >= 1 test matched)
            _run_cargo_filtered(self, ws, cargo.path, "comfyview-gpui", "poc")

    def test_t1_fa9_07_gpui_scripts_and_src_tauri_archival_transition(self) -> None:
        gpui_info = TargetRegistry().require("gpui-app")
        root = repo_root()

        run_path = root / "run.bat"
        build_path = root / "build.bat"
        self.assertTrue(run_path.is_file(), f"Missing {run_path}")
        self.assertTrue(build_path.is_file(), f"Missing {build_path}")

        run_bat = run_path.read_text(encoding="utf-8", errors="replace").lower()
        build_bat = build_path.read_text(encoding="utf-8", errors="replace").lower()
        tauri_info = TargetRegistry(root).get("src-tauri", refresh=True)
        post_m24 = (
            os.environ.get("COMFYVIEW_E2E_POST_M24", "").strip() == "1"
            or tauri_info.status == "archived"
        )

        if post_m24:
            self.assertNotIn("tauri dev", run_bat)
            self.assertNotIn("tauri build", build_bat)
            self.assertTrue(
                "comfyview-gpui" in run_bat or "cargo run" in run_bat,
                "run.bat not switched to GPUI",
            )
            self.assertTrue(
                "comfyview-gpui" in build_bat or "cargo build" in build_bat,
                "build.bat not switched to GPUI",
            )
            self.assertEqual(
                tauri_info.status,
                "archived",
                f"Expected src-tauri archived after GPUI transition, got {tauri_info.status!r}",
            )
        else:
            self.assertEqual(
                gpui_info.status,
                "ready",
                f"Expected gpui-app ready before M2.4 transition, got {gpui_info.status!r}",
            )
            self.assertEqual(
                tauri_info.status,
                "ready",
                f"Expected src-tauri ready before M2.4 transition, got {tauri_info.status!r}",
            )
            self.assertIn("tauri dev", run_bat, "Pre-M2.4 run.bat should still target tauri dev")
            self.assertIn("tauri build", build_bat, "Pre-M2.4 build.bat should still target tauri build")
            self.assertNotIn(
                "comfyview-gpui",
                run_bat,
                "Half-transitioned state: run.bat references comfyview-gpui while src-tauri is active",
            )
            self.assertNotIn(
                "comfyview-gpui",
                build_bat,
                "Half-transitioned state: build.bat references comfyview-gpui while src-tauri is active",
            )
