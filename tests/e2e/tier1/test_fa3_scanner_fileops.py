"""Tier 1 E2E tests for FA3: Folder Scanning, Watcher, Browser, File Ops & Folder Actions."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import time
import unittest
from pathlib import Path

from tests.e2e.fixtures.generator import make_a1111_png, make_jpeg, make_png, make_webp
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
            '[package]\nname = "e2e_fa3_probe"\nversion = "0.1.0"\nedition = "2021"\n\n'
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


def _enable_mobile_settings(
    ws: TempWorkspace,
    port: int,
    folder: Path,
    *,
    recursive: bool = False,
) -> None:
    norm = str(folder).replace("\\", "/")
    payload: dict[str, object] = {
        "session": {"recentFolders": [norm]},
        "mobileServer": {
            "enabled": True,
            "port": port,
            "localOnly": True,
            "authorizedFolders": [norm],
        },
        "viewer": {"recursive": recursive},
    }
    (ws.app_data_dir / "settings.json").write_text(json.dumps(payload), encoding="utf-8")


def _spawn_gpui_with_mobile(
    ws: TempWorkspace,
    gpui_path: Path,
    folder: Path,
    port: int,
    *,
    min_rows: int = 1,
    timeout: float = 25.0,
) -> tuple[subprocess.Popen[bytes], MobileFeedClient, Path]:
    stdout_log = ws.temp_dir / f"gpui_fa3_out_{time.monotonic_ns()}.log"
    stderr_log = ws.temp_dir / f"gpui_fa3_err_{time.monotonic_ns()}.log"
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
            err_txt = stderr_log.read_text(encoding="utf-8", errors="replace")
            raise AssertionError(f"gpui-app exited with code {rc}: {err_txt}")
        if db_path.is_file():
            try:
                with SqliteV3Oracle(db_path, timeout=1.0) as oracle:
                    cnt = oracle.conn.execute("SELECT COUNT(*) FROM images").fetchone()[0]
                    if cnt >= min_rows:
                        resp = client.get_state()
                        if resp.status == 200:
                            return proc, client, db_path
            except Exception:
                pass
        time.sleep(0.15)
    raise AssertionError(f"Timed out waiting for gpui-app + mobile API on port {port}")


@e2e_test(tier=1, area="FA3")
class TestFa3ScannerFileOps(unittest.TestCase):
    """Happy-path opaque-box tests for scanner, watcher, sort, Keep/Trash/Undo, Folder Actions & tree."""

    def test_t1_fa3_01_scanner_flat_vs_recursive_and_trash_keep_exclusion(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            port = alloc_port()
            _enable_mobile_settings(ws, port, ws.library_dir, recursive=False)

            (ws.library_dir / "root_a.png").write_bytes(make_a1111_png(positive="1girl, root"))
            (ws.library_dir / "root_b.jpg").write_bytes(make_jpeg(32, 32, parameters="root jpg"))
            (ws.library_dir / "root_c.webp").write_bytes(make_webp(32, 32, parameters="root webp"))
            (ws.library_dir / "notes.txt").write_text("not an image", encoding="utf-8")

            for rel in (
                "sub/nested.png",
                "_Trash/trashed.png",
                "_Keep/kept.png",
                "sub/_Trash/sub_trashed.png",
                "sub/_Keep/sub_kept.png",
            ):
                p = ws.library_dir / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_bytes(make_png(24, 24))

            # 1. Flat scan (viewer.recursive=False)
            proc, client, db_path = _spawn_gpui_with_mobile(
                ws, gpui.path, ws.library_dir, port, min_rows=3
            )
            try:
                root_norm = str(ws.library_dir).replace("\\", "/")
                flat = client.get_images(root_norm)
                self.assertEqual(flat.status, 200)
                flat_names = {item["name"] for item in flat.json().get("images", [])}
                self.assertEqual(flat_names, {"root_a.png", "root_b.jpg", "root_c.webp"})
            finally:
                ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_path) as oracle:
                flat_db_names = {
                    r[0] for r in oracle.conn.execute("SELECT name FROM images").fetchall()
                }
                self.assertEqual(flat_db_names, {"root_a.png", "root_b.jpg", "root_c.webp"})

            # 2. Recursive scan (viewer.recursive=True) indexes sub/nested.png, still excludes _Trash/_Keep/.txt
            _enable_mobile_settings(ws, port, ws.library_dir, recursive=True)
            proc2, _, db_path2 = _spawn_gpui_with_mobile(
                ws, gpui.path, ws.library_dir, port, min_rows=4
            )
            ws.tracker.terminate(proc2)

            with SqliteV3Oracle(db_path2) as oracle2:
                rows = oracle2.conn.execute("SELECT name, path FROM images").fetchall()
                rec_names = {r["name"] for r in rows}
                self.assertEqual(
                    rec_names,
                    {"root_a.png", "root_b.jpg", "root_c.webp", "nested.png"},
                )
                for r in rows:
                    p = str(r["path"])
                    self.assertNotIn("/_Trash/", p)
                    self.assertNotIn("/_Keep/", p)
                    self.assertFalse(p.endswith(".txt"))

    def test_t1_fa3_02_scanner_sort_modes_newest_oldest_az_za(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            port = alloc_port()
            _enable_mobile_settings(ws, port, ws.library_dir)

            # Names in alphabetical order differ intentionally from mtime order
            ordered = [
                ("delta.png", 1_700_000_100),
                ("alpha.png", 1_700_000_200),
                ("gamma.png", 1_700_000_300),
                ("beta.png", 1_700_000_400),
            ]
            for fname, mtime in ordered:
                fp = ws.library_dir / fname
                fp.write_bytes(make_png(24, 24))
                os.utime(fp, (mtime, mtime))

            proc, client, _ = _spawn_gpui_with_mobile(
                ws, gpui.path, ws.library_dir, port, min_rows=4
            )
            try:
                root_norm = str(ws.library_dir).replace("\\", "/")
                newest = [
                    item["name"]
                    for item in client.get_images(root_norm, sort="mtime_desc").json()["images"]
                ]
                oldest = [
                    item["name"]
                    for item in client.get_images(root_norm, sort="mtime").json()["images"]
                ]
                az = [
                    item["name"]
                    for item in client.get_images(root_norm, sort="name").json()["images"]
                ]
                za = [
                    item["name"]
                    for item in client.get_images(root_norm, sort="name_desc").json()["images"]
                ]

                self.assertEqual(newest, ["beta.png", "gamma.png", "alpha.png", "delta.png"])
                self.assertEqual(oldest, ["delta.png", "alpha.png", "gamma.png", "beta.png"])
                self.assertEqual(az, ["alpha.png", "beta.png", "delta.png", "gamma.png"])
                self.assertEqual(za, ["gamma.png", "delta.png", "beta.png", "alpha.png"])
            finally:
                ws.tracker.terminate(proc)

    def test_t1_fa3_03_incremental_watcher_delta_on_add_and_delete(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            port = alloc_port()
            _enable_mobile_settings(ws, port, ws.library_dir)

            for idx in range(5):
                (ws.library_dir / f"init_{idx:02d}.png").write_bytes(
                    make_a1111_png(positive=f"1girl, initial_{idx}")
                )

            proc, client, db_path = _spawn_gpui_with_mobile(
                ws, gpui.path, ws.library_dir, port, min_rows=5
            )
            try:
                (ws.library_dir / "live_add_1.png").write_bytes(
                    make_a1111_png(positive="1girl, live_added_one")
                )
                (ws.library_dir / "live_add_2.png").write_bytes(
                    make_a1111_png(positive="1girl, live_added_two")
                )
                (ws.library_dir / "init_00.png").unlink()

                root_norm = str(ws.library_dir).replace("\\", "/")
                deadline = time.monotonic() + 12.0
                names: set[str] = set()
                while time.monotonic() < deadline:
                    resp = client.get_images(root_norm)
                    if resp.status == 200:
                        names = {it["name"] for it in resp.json().get("images", [])}
                        if (
                            "live_add_1.png" in names
                            and "live_add_2.png" in names
                            and "init_00.png" not in names
                        ):
                            break
                    time.sleep(0.2)
                self.assertEqual(
                    names,
                    {"init_01.png", "init_02.png", "init_03.png", "init_04.png", "live_add_1.png", "live_add_2.png"},
                )
            finally:
                ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_path) as oracle:
                oracle.assert_no_orphans()

    def test_t1_fa3_04_keep_trash_50_step_undo_and_collision_restore(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            port = alloc_port()
            _enable_mobile_settings(ws, port, ws.library_dir)

            # Seed 53 images for 50-step Undo verification plus collision filename
            first_bytes = make_a1111_png(positive="1girl, first_version", color=(10, 20, 30, 255))
            second_bytes = make_a1111_png(positive="1girl, second_version", color=(200, 10, 10, 255))
            target = ws.library_dir / "ComfyUI_00001_.png"
            target.write_bytes(first_bytes)
            norm_target = str(target).replace("\\", "/")

            batch_files = []
            for idx in range(52):
                p = ws.library_dir / f"step_{idx:03d}.png"
                p.write_bytes(make_png(16, 16))
                batch_files.append(p)

            proc, client, db_path = _spawn_gpui_with_mobile(
                ws, gpui.path, ws.library_dir, port, min_rows=53
            )
            try:
                # Keep first -> recreate same filename -> Keep second => triggers _1 collision
                r1 = client.post_action("keep", path=norm_target)
                self.assertEqual(r1.status, 200)
                target.write_bytes(second_bytes)
                r2 = client.post_action("keep", path=norm_target)
                self.assertEqual(r2.status, 200)

                keep_dir = ws.library_dir / "_Keep"
                self.assertTrue((keep_dir / "ComfyUI_00001_.png").is_file())
                self.assertTrue((keep_dir / "ComfyUI_00001__1.png").is_file())
                self.assertEqual((keep_dir / "ComfyUI_00001_.png").read_bytes(), second_bytes)
                self.assertEqual((keep_dir / "ComfyUI_00001__1.png").read_bytes(), first_bytes)

                # Undo requires the ORIGINAL path (with prev_action="keep")
                undo_r = client.post_action(
                    "undo",
                    path=norm_target,
                    prev_action="keep",
                )
                self.assertEqual(undo_r.status, 200, undo_r.text())
                self.assertTrue(target.is_file())
                self.assertEqual(target.read_bytes(), second_bytes)

                # Exercise 50-step Trash + Undo batch cycle via mobile API (passing original path)
                for p in batch_files[:50]:
                    act_r = client.post_action("trash", path=str(p).replace("\\", "/"))
                    self.assertEqual(act_r.status, 200)
                for p in reversed(batch_files[:50]):
                    u_r = client.post_action(
                        "undo",
                        path=str(p).replace("\\", "/"),
                        prev_action="trash",
                    )
                    self.assertEqual(u_r.status, 200, u_r.text())
                    self.assertTrue(p.is_file(), f"Undo failed for {p.name}")
            finally:
                ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_path) as oracle:
                oracle.assert_no_orphans()

    def test_t1_fa3_05_folder_actions_confirmation_auto_classify_nsfw_and_nas_move(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            (ws.library_dir / "landscape").mkdir()
            (ws.library_dir / "knight").mkdir()
            (ws.library_dir / "_Keep").mkdir()
            (ws.library_dir / "mountain_landscape.png").write_bytes(
                make_a1111_png(positive="scenic view, alpine")
            )
            (ws.library_dir / "hero.png").write_bytes(
                make_a1111_png(positive="1boy, knight, armor")
            )
            (ws.library_dir / "astronaut.png").write_bytes(
                make_a1111_png(positive="astronaut in nebula")
            )
            (ws.library_dir / "sfw.png").write_bytes(
                make_a1111_png(positive="1girl, solo", negative="nsfw, nude")
            )
            (ws.library_dir / "explicit.png").write_bytes(
                make_a1111_png(positive="1girl, nsfw, nude")
            )

            # 1. Launching gpui-app on folder MUST NOT auto-move files without explicit confirmation
            stdout_log = ws.temp_dir / "fa3_05_out.log"
            stderr_log = ws.temp_dir / "fa3_05_err.log"
            with stdout_log.open("wb") as out_f, stderr_log.open("wb") as err_f:
                proc = ws.spawn(
                    [str(gpui.path), str(ws.library_dir)],
                    cwd=ws.repo_root,
                    env=ws.env(),
                    stdout=out_f,
                    stderr=err_f,
                )
            db_path = ws.app_data_dir / ".image_manager_v3.db"
            deadline = time.monotonic() + 20.0
            while time.monotonic() < deadline:
                if db_path.is_file():
                    try:
                        with SqliteV3Oracle(db_path, timeout=1.0) as oracle:
                            if oracle.conn.execute("SELECT COUNT(*) FROM images").fetchone()[0] >= 5:
                                break
                    except Exception:
                        pass
                time.sleep(0.15)
            ws.tracker.terminate(proc)

            for root_file in ("mountain_landscape.png", "hero.png", "astronaut.png", "sfw.png", "explicit.png"):
                self.assertTrue(
                    (ws.library_dir / root_file).is_file(),
                    f"Folder Action unexpectedly moved {root_file} without confirmation",
                )

            # 2. Explicitly invoke Folder Actions via gpui-app headless CLI hooks and assert real moves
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
            if "auto-classify" in help_out and "move-nsfw" in help_out:
                cls_proc = subprocess.run(
                    [str(gpui.path), "auto-classify", "--folder", str(ws.library_dir)],
                    cwd=str(ws.repo_root),
                    env=ws.env(),
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    timeout=30,
                    check=False,
                )
                self.assertEqual(cls_proc.returncode, 0, f"auto-classify failed: {cls_proc.stderr}")

                nsfw_proc = subprocess.run(
                    [str(gpui.path), "move-nsfw", "--folder", str(ws.library_dir)],
                    cwd=str(ws.repo_root),
                    env=ws.env(),
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    timeout=30,
                    check=False,
                )
                self.assertEqual(nsfw_proc.returncode, 0, f"move-nsfw failed: {nsfw_proc.stderr}")
            else:
                self.fail(
                    f"gpui-app does not expose headless auto-classify/move-nsfw CLI subcommands (--help output: {help_out!r})"
                )

            self.assertTrue((ws.library_dir / "landscape" / "mountain_landscape.png").is_file())
            self.assertTrue((ws.library_dir / "knight" / "hero.png").is_file())
            self.assertTrue((ws.library_dir / "astronaut.png").is_file())
            self.assertTrue((ws.library_dir / "nsfw" / "explicit.png").is_file())
            self.assertTrue((ws.library_dir / "sfw.png").is_file())

    def test_t1_fa3_06_clipboard_validate_path_and_folder_browser_tree(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        comfy_core = TargetRegistry().require("comfy-core")
        cargo = TargetRegistry().require("cargo")
        assert gpui.path is not None and comfy_core.path is not None and cargo.path is not None

        with TempWorkspace() as ws:
            port = alloc_port()
            _enable_mobile_settings(ws, port, ws.library_dir)

            (ws.library_dir / "A").mkdir()
            (ws.library_dir / "B" / "deep").mkdir(parents=True)
            (ws.library_dir / "B" / "img1.png").write_bytes(make_png(16, 16))
            (ws.library_dir / "B" / "img2.png").write_bytes(make_png(16, 16))
            (ws.library_dir / "B" / "deep" / "1.webp").write_bytes(make_webp(16, 16))
            dot_git = ws.library_dir / ".git"
            dot_git.mkdir()
            (dot_git / "ignored.png").write_bytes(make_png(16, 16))

            # 1. Verify /api/subfolders on gpui-app mobile server
            proc, client, _ = _spawn_gpui_with_mobile(
                ws, gpui.path, ws.library_dir, port, min_rows=0
            )
            try:
                root_norm = str(ws.library_dir).replace("\\", "/")
                sub_resp = client.get_subfolders(root_norm)
                self.assertEqual(sub_resp.status, 200)
                nodes = sub_resp.json()
                names = {n["name"]: n for n in nodes}
                self.assertIn("A", names)
                self.assertIn("B", names)
                self.assertNotIn(".git", names)
                for node in nodes:
                    self.assertTrue(node.get("path"))
            finally:
                ws.tracker.terminate(proc)

            # 2. Probe comfy_core::{validate_path, check_under_root, check_picked_file}
            outside_file = ws.root / "outside_secret.png"
            outside_file.write_bytes(make_png(16, 16))
            probe_rs = f"""
use comfy_core::{{check_picked_file, check_under_root, validate_path}};
use std::path::Path;

fn main() {{
    let root = Path::new({json.dumps(str(ws.library_dir))});
    let resolved_root = root.canonicalize().unwrap();

    // Valid inside root + missing undo target inside root allowed
    assert!(validate_path(root, &root.join("B/img1.png")).is_ok());
    assert!(validate_path(root, &root.join("A/missing_undo_target.png")).is_ok());

    // Traversal and outside-root paths rejected
    assert!(validate_path(root, &root.join("../outside_secret.png")).is_err());
    assert!(check_under_root({json.dumps(str(outside_file))}, &resolved_root).is_err());
    assert!(check_under_root({json.dumps(str(ws.library_dir / "B" / "img1.png"))}, &resolved_root).is_ok());

    // check_picked_file accepts regular file and rejects directory or missing file
    assert!(check_picked_file(&root.join("B/img1.png")).is_ok());
    assert!(check_picked_file(&root.join("B")).is_err());
    assert!(check_picked_file(&root.join("nonexistent.png")).is_err());

    println!("{{}}", "{{\\"ok\\": true}}");
}}
"""
            res = _run_comfy_probe(ws, cargo.path, probe_rs)
            self.assertTrue(res.get("ok"))
