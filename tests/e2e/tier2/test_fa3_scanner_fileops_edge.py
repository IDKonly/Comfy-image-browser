"""Tier 2 E2E edge/boundary/negative tests for FA3: Scanner, Watcher, File Ops & Browser."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import time
import unittest
from pathlib import Path

from tests.e2e.fixtures.generator import create_unicode_fixtures, make_a1111_png, make_corrupt, make_png
from tests.e2e.lib.oracles import MobileFeedClient, SqliteV3Oracle
from tests.e2e.lib.targets import TargetRegistry
from tests.e2e.lib.workspace import TempWorkspace, alloc_port, e2e_test


def _cargo_env(ws: TempWorkspace, extra: dict[str, str] | None = None) -> dict[str, str]:
    merged: dict[str, str] = {}
    rustup_home = os.environ.get("RUSTUP_HOME", "").strip() or str(Path.home() / ".rustup")
    cargo_home = os.environ.get("CARGO_HOME", "").strip() or str(Path.home() / ".cargo")
    if Path(rustup_home).is_dir():
        merged["RUSTUP_HOME"] = rustup_home
    if Path(cargo_home).is_dir():
        merged["CARGO_HOME"] = cargo_home
    out = ws.env(merged)
    for key in ("APPDATA", "LOCALAPPDATA", "USERPROFILE", "HOME"):
        val = os.environ.get(key)
        if val:
            out[key] = val
    out.setdefault("SCCACHE_SERVER_PORT", "4231")
    if not out["SCCACHE_SERVER_PORT"].strip():
        out["SCCACHE_SERVER_PORT"] = "4231"
    sccache_dir = os.environ.get("SCCACHE_DIR", "").strip()
    if sccache_dir:
        out["SCCACHE_DIR"] = sccache_dir
    if extra:
        out.update(extra)
    return out


def _run_comfy_probe(
    ws: TempWorkspace,
    cargo_path: Path,
    main_rs: str,
    *,
    timeout: float = 120.0,
) -> dict[str, object]:
    """Compile & run an ephemeral Rust probe linking `crates/comfy-core`."""
    probe_dir = ws.temp_dir / f"comfy_probe_{time.monotonic_ns()}"
    src_dir = probe_dir / "src"
    src_dir.mkdir(parents=True, exist_ok=True)
    comfy_core_dir = str((ws.repo_root / "crates" / "comfy-core").resolve()).replace("\\", "/")
    (probe_dir / "Cargo.toml").write_text(
        (
            '[package]\nname = "e2e_fa3_edge_probe"\nversion = "0.1.0"\nedition = "2021"\n\n'
            '[dependencies]\n'
            f'comfy-core = {{ path = "{comfy_core_dir}" }}\n'
            'serde_json = "1"\n'
        ),
        encoding="utf-8",
    )
    lock_src = ws.repo_root / "Cargo.lock"
    if lock_src.is_file():
        shutil.copy2(lock_src, probe_dir / "Cargo.lock")
    (src_dir / "main.rs").write_text(main_rs, encoding="utf-8")

    proc = subprocess.run(
        [
            str(cargo_path),
            "run",
            "--manifest-path",
            str(probe_dir / "Cargo.toml"),
            "--offline",
        ],
        cwd=str(ws.repo_root),
        env=_cargo_env(ws),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
        check=False,
    )
    if proc.returncode != 0:
        raise AssertionError(
            f"comfy-core probe failed (exit={proc.returncode}):\n{proc.stdout}\n{proc.stderr}"
        )
    lines = [ln.strip() for ln in proc.stdout.splitlines() if ln.strip()]
    if not lines:
        return {}
    return json.loads(lines[-1])


def _spawn_gpui_mobile(
    ws: TempWorkspace,
    gpui_path: Path,
    folder: Path,
    port: int,
    *,
    min_rows: int = 1,
    timeout: float = 25.0,
) -> tuple[subprocess.Popen[bytes], MobileFeedClient, Path]:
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
    stdout_log = ws.temp_dir / f"gpui_t2_fa3_out_{time.monotonic_ns()}.log"
    stderr_log = ws.temp_dir / f"gpui_t2_fa3_err_{time.monotonic_ns()}.log"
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

    client = MobileFeedClient("127.0.0.1", port)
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
                    if cnt >= min_rows and client.get_state().status == 200:
                        return proc, client, db_path
            except Exception:
                pass
        time.sleep(0.15)
    raise AssertionError(f"Timed out waiting for gpui-app mobile server on port {port}")


@e2e_test(tier=2, area="FA3")
class TestFa3ScannerFileOpsEdge(unittest.TestCase):
    """Boundary, negative, and corner cases for FA3 scanner, file ops, clipboard & browser."""

    def test_t2_fa3_01_unicode_korean_paths_spaces_brackets_scan_move_undo(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            port = alloc_port()
            ko_base = ws.unicode_dir("한글_라이브러리/별빛 세트")
            created = create_unicode_fixtures(ko_base)
            self.assertEqual(len(created), 4)

            proc, client, db_path = _spawn_gpui_mobile(
                ws, gpui.path, ko_base, port, min_rows=1
            )
            try:
                target = created[0]
                norm_target = str(target).replace("\\", "/")
                keep_resp = client.post_action("keep", path=norm_target)
                self.assertEqual(keep_resp.status, 200)
                kept_file = target.parent / "_Keep" / target.name
                self.assertTrue(kept_file.is_file(), f"Missing kept Unicode file: {kept_file}")

                # Undo takes the ORIGINAL path with prev_action="keep"
                undo_resp = client.post_action(
                    "undo",
                    path=norm_target,
                    prev_action="keep",
                )
                self.assertEqual(undo_resp.status, 200, undo_resp.text())
                self.assertTrue(target.is_file(), "Undo failed to restore Unicode file")
            finally:
                ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_path) as oracle:
                oracle.assert_normalized_paths()
                oracle.assert_no_orphans()

    def test_t2_fa3_02_unc_and_drive_root_boundary_validate_path_and_nas_at_root(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        comfy_core = TargetRegistry().require("comfy-core")
        cargo = TargetRegistry().require("cargo")
        assert gpui.path is not None and comfy_core.path is not None and cargo.path is not None

        with TempWorkspace() as ws:
            # 1. Probe comfy-core path root & traversal boundary checks
            probe_rs = f"""
use comfy_core::{{check_under_root, normalize_folder_scope, scope_bounds, validate_path}};
use std::path::Path;

fn main() {{
    assert_eq!(normalize_folder_scope("C:/"), "C:/");
    assert_eq!(normalize_folder_scope("//"), "//");
    assert_eq!(normalize_folder_scope("//server/share/"), "//server/share");
    assert_eq!(scope_bounds("C:/"), ("C:/".into(), "C:/".into(), "C:0".into()));
    assert_eq!(scope_bounds("//server/share/"), ("//server/share".into(), "//server/share/".into(), "//server/share0".into()));

    let lib = Path::new({json.dumps(str(ws.library_dir))});
    let resolved = lib.canonicalize().unwrap();
    assert!(validate_path(lib, &lib.join("../outside")).is_err());
    assert!(check_under_root({json.dumps(str(ws.root))}, &resolved).is_err());
    assert!(check_under_root("C:/", &resolved).is_err());
    println!("{{}}", "{{\\"ok\\": true}}");
}}
"""
            res = _run_comfy_probe(ws, cargo.path, probe_rs)
            self.assertTrue(res.get("ok"))

            # 2. Verify gpui-app mobile routes strictly enforce 403 for unauthorized roots/traversals
            port = alloc_port()
            (ws.library_dir / "ok.png").write_bytes(make_png(16, 16))
            proc, client, _ = _spawn_gpui_mobile(
                ws, gpui.path, ws.library_dir, port, min_rows=1
            )
            try:
                for bad_path in ("C:/", "//server/share", str(ws.root), "../outside"):
                    r_sub = client.get_subfolders(bad_path)
                    self.assertEqual(r_sub.status, 403, f"Expected 403 on /api/subfolders for {bad_path}, got {r_sub.status}")
                    r_imgs = client.get_images(bad_path)
                    self.assertEqual(r_imgs.status, 403, f"Expected 403 on /api/images for {bad_path}, got {r_imgs.status}")
            finally:
                ws.tracker.terminate(proc)

    def test_t2_fa3_03_partial_failure_move_batch_result_no_panic(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            port = alloc_port()
            v1 = ws.library_dir / "valid1.png"
            v2 = ws.library_dir / "valid2.png"
            v1.write_bytes(make_png(16, 16))
            v2.write_bytes(make_png(16, 16))
            outside = ws.root / "outside_root.png"
            outside.write_bytes(make_png(16, 16))
            missing = ws.library_dir / "nonexistent.png"

            proc, client, db_path = _spawn_gpui_mobile(
                ws, gpui.path, ws.library_dir, port, min_rows=2
            )
            try:
                v1_norm = str(v1).replace("\\", "/")
                v2_norm = str(v2).replace("\\", "/")
                outside_norm = str(outside).replace("\\", "/")
                missing_norm = str(missing).replace("\\", "/")

                resp = client.post_action(
                    "trash",
                    paths=[v1_norm, missing_norm, outside_norm, v2_norm],
                )
                self.assertEqual(resp.status, 200, resp.text())
                batch_data = resp.json()
                self.assertEqual(set(batch_data.get("done", [])), {v1_norm, v2_norm})
                failed_paths = {f["path"] for f in batch_data.get("failed", [])}
                self.assertEqual(failed_paths, {missing_norm, outside_norm})

                self.assertTrue((ws.library_dir / "_Trash" / "valid1.png").is_file())
                self.assertTrue((ws.library_dir / "_Trash" / "valid2.png").is_file())
                self.assertTrue(outside.is_file(), "Outside-root file must never be moved")
            finally:
                ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_path) as oracle:
                oracle.assert_no_orphans()

    def test_t2_fa3_04_permanent_delete_in_trash_cannot_undo(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            port = alloc_port()
            target = ws.library_dir / "doomed.png"
            target.write_bytes(make_a1111_png(positive="1girl, doomed"))
            target_norm = str(target).replace("\\", "/")

            proc, client, db_path = _spawn_gpui_mobile(
                ws, gpui.path, ws.library_dir, port, min_rows=1
            )
            try:
                r1 = client.post_action("trash", path=target_norm)
                self.assertEqual(r1.status, 200)
                trashed = ws.library_dir / "_Trash" / "doomed.png"
                trashed_norm = str(trashed).replace("\\", "/")
                self.assertTrue(trashed.is_file())

                r2 = client.post_action("trash", path=trashed_norm)
                self.assertEqual(r2.status, 200)
                self.assertFalse(trashed.exists())
                self.assertFalse(target.exists())

                # 1. Undo on _Trash path -> 400 ("Deleted permanently; there is nothing to undo")
                undo_bucket = client.post_action(
                    "undo",
                    path=trashed_norm,
                    prev_action="trash",
                )
                self.assertEqual(undo_bucket.status, 400)

                # 2. Undo on original path -> 403/500 (missing from _Trash), never resurrects file
                undo_orig = client.post_action(
                    "undo",
                    path=target_norm,
                    prev_action="trash",
                )
                self.assertIn(undo_orig.status, (400, 403, 500))
                self.assertFalse(target.exists())
                self.assertFalse(trashed.exists())
            finally:
                ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_path) as oracle:
                oracle.assert_no_orphans()

    def test_t2_fa3_05_windows_forbidden_chars_traversal_and_undo_reoccupied_collision(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            port = alloc_port()
            orig_bytes = make_a1111_png(positive="1girl, original_old", color=(10, 20, 30, 255))
            new_bytes = make_a1111_png(positive="1girl, reoccupied_new", color=(200, 180, 10, 255))
            target = ws.library_dir / "x.png"
            target.write_bytes(orig_bytes)
            outside_file = ws.root / "outside_escape.png"
            outside_file.write_bytes(make_png(8, 8))

            proc, client, db_path = _spawn_gpui_mobile(
                ws, gpui.path, ws.library_dir, port, min_rows=1
            )
            try:
                # Forbidden chars / traversal in desktop mobile routes must return 403
                bad_paths = [
                    str(ws.library_dir / ".." / "outside_escape.png").replace("\\", "/"),
                    str(outside_file).replace("\\", "/"),
                    str(ws.library_dir / "bad:name.png").replace("\\", "/"),
                    str(ws.library_dir / "bad*name.png").replace("\\", "/"),
                    str(ws.library_dir / "bad?name.png").replace("\\", "/"),
                ]
                for bad_path in bad_paths:
                    r_act = client.post_action("trash", path=bad_path)
                    self.assertEqual(r_act.status, 403, f"Expected 403 on post_action for {bad_path!r}, got {r_act.status}")
                    r_img = client.get_image(bad_path)
                    self.assertEqual(r_img.status, 403, f"Expected 403 on get_image for {bad_path!r}, got {r_img.status}")
                self.assertTrue(outside_file.is_file())

                # Trash x.png -> recreate x.png -> Undo (original path) -> restores as x_1.png without clobbering
                target_norm = str(target).replace("\\", "/")
                self.assertEqual(client.post_action("trash", path=target_norm).status, 200)
                target.write_bytes(new_bytes)
                undo_r = client.post_action(
                    "undo",
                    path=target_norm,
                    prev_action="trash",
                )
                self.assertEqual(undo_r.status, 200, undo_r.text())
                self.assertEqual(target.read_bytes(), new_bytes)
                reoccupied_restore = ws.library_dir / "x_1.png"
                self.assertTrue(reoccupied_restore.is_file())
                self.assertEqual(reoccupied_restore.read_bytes(), orig_bytes)
            finally:
                ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_path) as oracle:
                oracle.assert_no_orphans()

    def test_t2_fa3_06_offline_nas_resilience_and_zero_byte_incomplete_file_skip(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            port = alloc_port()
            (ws.library_dir / "empty.png").write_bytes(make_corrupt("empty"))
            (ws.library_dir / "trunc.png").write_bytes(make_corrupt("truncated_png_no_iend"))
            (ws.library_dir / "trunc.jpg").write_bytes(make_corrupt("truncated_jpeg_no_eoi"))
            (ws.library_dir / "bad.webp").write_bytes(make_corrupt("truncated_webp_riff_mismatch"))
            (ws.library_dir / "valid.png").write_bytes(make_a1111_png(positive="1girl, complete"))

            proc, client, db_path = _spawn_gpui_mobile(
                ws, gpui.path, ws.library_dir, port, min_rows=1
            )
            try:
                root_norm = str(ws.library_dir).replace("\\", "/")
                imgs = client.get_images(root_norm)
                self.assertEqual(imgs.status, 200)
                listed_names = {item["name"] for item in imgs.json().get("images", [])}
                self.assertIn("valid.png", listed_names)

                # Offline / unmounted UNC must fail fast with 403 without hanging
                t0 = time.monotonic()
                r_offline = client.get_subfolders("//192.0.2.254/offline_share")
                elapsed = time.monotonic() - t0
                self.assertLess(elapsed, 5.0)
                self.assertEqual(r_offline.status, 403)
            finally:
                ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_path) as oracle:
                oracle.assert_no_orphans()
                db_names = {
                    r[0] for r in oracle.conn.execute("SELECT name FROM images").fetchall()
                }
                self.assertEqual(db_names, {"valid.png"})
