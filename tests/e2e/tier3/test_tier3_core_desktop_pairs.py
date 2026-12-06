"""Tier 3 E2E pairwise cross-feature tests: Core & Desktop pairs (FA1-FA4, FA8, FA9)."""

from __future__ import annotations

import ctypes
import ctypes.wintypes as wintypes
import json
import os
import re
import shutil
import struct
import subprocess
import time
import unittest
import zlib
from pathlib import Path
from typing import Any

from tests.e2e.fixtures.generator import (
    make_a1111_png,
    make_comfy_png,
    make_jpeg,
    make_png,
    make_text_queue_png,
    make_trailing_chunk_png,
    make_webp,
)
from tests.e2e.lib.oracles import (
    ImageOracle,
    MobileFeedClient,
    SettingsOracle,
    SqliteV3Oracle,
)
from tests.e2e.lib.targets import TargetRegistry
from tests.e2e.lib.workspace import TempWorkspace, alloc_port, e2e_test


class _Win32CredentialW(ctypes.Structure):
    _fields_ = [
        ("Flags", wintypes.DWORD),
        ("Type", wintypes.DWORD),
        ("TargetName", wintypes.LPWSTR),
        ("Comment", wintypes.LPWSTR),
        ("LastWritten", wintypes.FILETIME),
        ("CredentialBlobSize", wintypes.DWORD),
        ("CredentialBlob", ctypes.POINTER(ctypes.c_ubyte)),
        ("Persist", wintypes.DWORD),
        ("AttributeCount", wintypes.DWORD),
        ("Attributes", ctypes.c_void_p),
        ("TargetAlias", wintypes.LPWSTR),
        ("UserName", wintypes.LPWSTR),
    ]


def _read_win32_credential(target_name: str) -> dict[str, object] | None:
    """Read an existing Windows Credential Manager generic entry, or None if absent."""
    if os.name != "nt":
        return None
    pcred_t = ctypes.POINTER(_Win32CredentialW)
    advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)
    advapi32.CredReadW.argtypes = [
        wintypes.LPCWSTR,
        wintypes.DWORD,
        wintypes.DWORD,
        ctypes.POINTER(pcred_t),
    ]
    advapi32.CredReadW.restype = wintypes.BOOL
    advapi32.CredFree.argtypes = [ctypes.c_void_p]
    advapi32.CredFree.restype = None

    pcred = pcred_t()
    ctypes.set_last_error(0)
    if not advapi32.CredReadW(target_name, 1, 0, ctypes.byref(pcred)):
        err = ctypes.get_last_error()
        if err == 1168:  # ERROR_NOT_FOUND
            return None
        raise OSError(err, f"CredReadW failed for {target_name!r}")
    try:
        c = pcred.contents
        blob = (
            bytes(c.CredentialBlob[: c.CredentialBlobSize])
            if c.CredentialBlobSize and c.CredentialBlob
            else b""
        )
        return {
            "Flags": int(c.Flags),
            "Type": int(c.Type),
            "TargetName": c.TargetName,
            "Comment": c.Comment,
            "CredentialBlob": blob,
            "Persist": int(c.Persist),
            "TargetAlias": c.TargetAlias,
            "UserName": c.UserName,
        }
    finally:
        advapi32.CredFree(pcred)


def _restore_win32_credential(target_name: str, snapshot: dict[str, object] | None) -> None:
    """Restore a previously saved Windows Credential Manager entry, or delete if none existed."""
    if os.name != "nt":
        return
    if snapshot is None:
        _delete_win32_credential(target_name)
        return
    advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)
    advapi32.CredWriteW.argtypes = [ctypes.POINTER(_Win32CredentialW), wintypes.DWORD]
    advapi32.CredWriteW.restype = wintypes.BOOL

    blob = bytes(snapshot["CredentialBlob"])  # type: ignore[arg-type]
    buf = (ctypes.c_ubyte * len(blob)).from_buffer_copy(blob) if blob else None
    cred = _Win32CredentialW()
    cred.Flags = int(snapshot["Flags"])  # type: ignore[arg-type]
    cred.Type = int(snapshot["Type"])  # type: ignore[arg-type]
    cred.TargetName = snapshot["TargetName"]  # type: ignore[assignment]
    cred.Comment = snapshot["Comment"]  # type: ignore[assignment]
    cred.CredentialBlobSize = len(blob)
    cred.CredentialBlob = (
        ctypes.cast(buf, ctypes.POINTER(ctypes.c_ubyte)) if buf is not None else None
    )
    cred.Persist = int(snapshot["Persist"])  # type: ignore[arg-type]
    cred.AttributeCount = 0
    cred.Attributes = None
    cred.TargetAlias = snapshot["TargetAlias"]  # type: ignore[assignment]
    cred.UserName = snapshot["UserName"]  # type: ignore[assignment]
    if not advapi32.CredWriteW(ctypes.byref(cred), 0):
        raise OSError(ctypes.get_last_error(), f"CredWriteW failed restoring {target_name!r}")


def _delete_win32_credential(target_name: str) -> None:
    """Best-effort cleanup of a Windows Credential Manager generic entry."""
    if os.name != "nt":
        return
    advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)
    advapi32.CredDeleteW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD]
    advapi32.CredDeleteW.restype = wintypes.BOOL
    advapi32.CredDeleteW(target_name, 1, 0)


def _run_comfy_probe(
    ws: TempWorkspace,
    cargo_path: Path,
    main_rs: str,
    *,
    timeout: float = 300.0,
) -> dict[str, Any]:
    """Compile & run an ephemeral Rust probe linking `crates/comfy-core`."""
    probe_dir = ws.temp_dir / f"comfy_t3_probe_{time.monotonic_ns()}"
    src_dir = probe_dir / "src"
    src_dir.mkdir(parents=True, exist_ok=True)
    comfy_core_dir = (ws.repo_root / "crates" / "comfy-core").resolve().as_posix()
    (probe_dir / "Cargo.toml").write_text(
        (
            '[package]\nname = "e2e_t3_comfy_probe"\nversion = "0.1.0"\nedition = "2021"\n\n'
            "[dependencies]\n"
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
        env=ws.cargo_env(),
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


def _spawn_gpui_and_wait(
    ws: TempWorkspace,
    gpui_path: Path,
    args: list[str],
    *,
    wait_settings: bool = True,
    min_db_rows: int | None = None,
    mobile_port: int | None = None,
    timeout: float = 25.0,
) -> tuple[subprocess.Popen[bytes], Path, Path]:
    stdout_log = ws.temp_dir / f"gpui_t3_out_{time.monotonic_ns()}.log"
    stderr_log = ws.temp_dir / f"gpui_t3_err_{time.monotonic_ns()}.log"
    out_f = stdout_log.open("wb")
    err_f = stderr_log.open("wb")
    try:
        proc = ws.spawn(
            [str(gpui_path), *args],
            cwd=ws.repo_root,
            env=ws.env(),
            stdout=out_f,
            stderr=err_f,
        )
    finally:
        out_f.close()
        err_f.close()

    settings_path = ws.app_data_dir / "settings.json"
    db_path = ws.app_data_dir / ".image_manager_v3.db"
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        rc = proc.poll()
        if rc is not None and rc != 0:
            err_txt = stderr_log.read_text(encoding="utf-8", errors="replace")
            raise AssertionError(f"gpui-app exited unexpectedly with code {rc}: {err_txt}")

        settings_ok = (not wait_settings) or (
            settings_path.is_file() and settings_path.stat().st_size > 0
        )
        db_ok = True
        if min_db_rows is not None:
            db_ok = False
            if db_path.is_file():
                try:
                    with SqliteV3Oracle(db_path, timeout=1.0) as oracle:
                        cnt = oracle.conn.execute("SELECT COUNT(*) FROM images").fetchone()[0]
                        if cnt >= min_db_rows:
                            db_ok = True
                except Exception:
                    db_ok = False

        mobile_ok = True
        if mobile_port is not None:
            mobile_ok = False
            try:
                resp = MobileFeedClient("127.0.0.1", mobile_port, timeout=1.5).get_state()
                if resp.status in (200, 401):
                    mobile_ok = True
            except Exception:
                mobile_ok = False

        if settings_ok and db_ok and mobile_ok:
            return proc, stdout_log, stderr_log
        time.sleep(0.15)

    raise AssertionError(
        f"Timed out waiting for gpui-app readiness (settings={wait_settings}, "
        f"min_db_rows={min_db_rows}, mobile_port={mobile_port}): "
        f"{stderr_log.read_text(encoding='utf-8', errors='replace')}"
    )


def _run_cargo_gpui_filtered(
    testcase: unittest.TestCase,
    ws: TempWorkspace,
    cargo_path: Path,
    filter_str: str,
    *,
    timeout: float = 300.0,
) -> None:
    cmd = [
        str(cargo_path),
        "test",
        "--lib",
        "--manifest-path",
        str(ws.repo_root / "apps" / "comfyview-gpui" / "Cargo.toml"),
        "-p",
        "comfyview-gpui",
        filter_str,
    ]
    proc = subprocess.run(
        cmd,
        cwd=str(ws.repo_root),
        env=ws.cargo_env(),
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
        f"cargo test --lib -p comfyview-gpui {filter_str!r} failed:\n{proc.stdout}\n{proc.stderr}",
    )
    combined = f"{proc.stdout}\n{proc.stderr}"
    counts = [int(m) for m in re.findall(r"running (\d+) test", combined)]
    testcase.assertGreaterEqual(
        sum(counts),
        1,
        f"Filter {filter_str!r} matched 0 tests in comfyview-gpui:\n{combined}",
    )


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
    seed = 7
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
    for cand in (
        crop_out_dir / f"{stem}.png",
        crop_out_dir / f"{stem}_crop_1.png",
        src_png.parent / "cropped" / f"{stem}_crop_1.png",
    ):
        if cand.is_file():
            return cand
    raise AssertionError(f"Missing cropped output under {crop_out_dir}")


class TestTier3CoreDesktopPairs(unittest.TestCase):
    """Tier 3 pairwise cross-feature tests covering FA1-FA4, FA8, and FA9."""

    @e2e_test(tier=3, area=("FA1", "FA2"))
    def test_t3_01_fa1_fa2_migrated_settings_drive_v3_db_scan_and_fts5(self) -> None:
        reg = TargetRegistry()
        gpui = reg.require("gpui-app")
        reg.require("comfy-core")
        reg.require("cargo")
        assert gpui.path is not None

        with TempWorkspace(prefix="t3_01_") as ws:
            # Seed partial settings with recursive=True and graphMetadataFallback=False (before backendLegacyV1)
            (ws.app_data_dir / "settings.json").write_text(
                json.dumps(
                    {
                        "viewer": {
                            "recursive": True,
                            "graphMetadataFallback": False,
                        }
                    }
                ),
                encoding="utf-8",
            )
            (ws.app_data_dir / ".settings.json").write_text(
                json.dumps(
                    {
                        "workshop_filter": {
                            "exact_match": [],
                            "partial_match": ["watermark"],
                            "exceptions": ["best quality"],
                        },
                        "workshop_filter_saved_at": 1_700_000_123,
                    }
                ),
                encoding="utf-8",
            )
            (ws.app_data_dir / "default_exact_exclusion.txt").write_text(
                "masterpiece\nbest quality\n",
                encoding="utf-8",
            )

            sub_dir = ws.library_dir / "nested_album"
            sub_dir.mkdir(parents=True, exist_ok=True)
            (ws.library_dir / "root_a1111.png").write_bytes(
                make_a1111_png(positive="1girl, alpine_sunrise, silver hair", negative="lowres")
            )
            (sub_dir / "sub_a1111.png").write_bytes(
                make_a1111_png(positive="1boy, nested_glacier, knight", negative="blurry")
            )
            (ws.library_dir / "graph_only.png").write_bytes(
                make_comfy_png(
                    positive="1girl, suppressed_graph_only_token",
                    negative="bad_graph_neg",
                    korean_titles=True,
                    include_parameters=False,
                )
            )

            proc, _, _ = _spawn_gpui_and_wait(
                ws, gpui.path, [str(ws.library_dir)], min_db_rows=3
            )
            ws.tracker.terminate(proc)

            s_oracle = SettingsOracle(ws.app_data_dir)
            s_oracle.assert_no_temp_artifacts()
            s_oracle.assert_no_plaintext_secrets()
            self.assertTrue(
                s_oracle.data.get("migratedSources", {}).get("backendLegacyV1"),
                "Expected backendLegacyV1=True after migration",
            )
            self.assertTrue(s_oracle.data.get("viewer", {}).get("recursive"))
            self.assertFalse(s_oracle.data.get("viewer", {}).get("graphMetadataFallback"))
            exact = s_oracle.data.get("workshop", {}).get("filter", {}).get("exact_match", [])
            self.assertIn("masterpiece", exact)
            self.assertIn("best quality", exact)

            with SqliteV3Oracle(ws.app_data_dir / ".image_manager_v3.db") as db_oracle:
                db_oracle.assert_v3_schema()
                db_oracle.assert_normalized_paths()
                db_oracle.assert_no_orphans()

                nested_hits = {r["name"] for r in db_oracle.query_fts("nested_glacier")}
                self.assertEqual(nested_hits, {"sub_a1111.png"})

                root_hits = {r["name"] for r in db_oracle.query_fts("alpine_sunrise")}
                self.assertEqual(root_hits, {"root_a1111.png"})

                # graphMetadataFallback=false must suppress graph-only prompt extraction
                suppressed_hits = db_oracle.query_fts("suppressed_graph_only_token")
                self.assertEqual(
                    suppressed_hits,
                    [],
                    f"graphMetadataFallback=false should suppress graph-only prompt: {suppressed_hits}",
                )

    @e2e_test(tier=3, area=("FA1", "FA8"))
    def test_t3_02_fa1_fa8_keychain_secret_mobile_auth_and_root_scope(self) -> None:
        reg = TargetRegistry()
        gpui = reg.require("gpui-app")
        reg.require("comfy-core")
        cargo = reg.require("cargo")
        assert gpui.path is not None and cargo.path is not None

        secret_pw = f"T3_Keychain_{os.getpid()}_Pass!"
        mobile_target = "mobile_server_password.com.comfyview.app"
        saved_mobile_cred = _read_win32_credential(mobile_target)
        self.addCleanup(_restore_win32_credential, mobile_target, saved_mobile_cred)

        with TempWorkspace(prefix="t3_02_") as ws:
            port = alloc_port()
            norm_lib = str(ws.library_dir).replace("\\", "/")
            forbidden_dir = ws.output_dir / "forbidden_folder"
            forbidden_dir.mkdir(parents=True, exist_ok=True)
            (ws.library_dir / "allowed.png").write_bytes(make_a1111_png(positive="1girl, allowed"))
            (forbidden_dir / "secret.png").write_bytes(make_a1111_png(positive="1girl, secret"))

            (ws.app_data_dir / "settings.json").write_text(
                json.dumps(
                    {
                        "session": {"recentFolders": [norm_lib]},
                        "mobileServer": {
                            "enabled": True,
                            "port": port,
                            "localOnly": True,
                            "authorizedFolders": [norm_lib],
                        },
                    }
                ),
                encoding="utf-8",
            )

            probe_rs = f"""
use comfy_core::secrets::SecretStore;

fn main() {{
    let os_store = SecretStore::os();
    os_store.set_mobile_password({json.dumps(secret_pw)}).unwrap();
    assert_eq!(os_store.get_mobile_password().unwrap().as_deref(), Some({json.dumps(secret_pw)}));
    println!("{{}}", "{{\\"ok\\": true}}");
}}
"""
            try:
                res = _run_comfy_probe(ws, cargo.path, probe_rs)
                self.assertTrue(res.get("ok"))

                proc, _, _ = _spawn_gpui_and_wait(
                    ws,
                    gpui.path,
                    [str(ws.library_dir)],
                    min_db_rows=1,
                    mobile_port=port,
                )
                try:
                    client = MobileFeedClient("127.0.0.1", port)
                    self.assertEqual(client.get_state().status, 401)
                    self.assertEqual(client.login("wrong-pass").status, 401)
                    login_resp = client.login(secret_pw)
                    self.assertEqual(login_resp.status, 303)
                    set_cookie = login_resp.headers.get("set-cookie", "")
                    self.assertIn("HttpOnly", set_cookie)
                    self.assertIn("cv_session=", set_cookie)
                    self.assertNotIn(secret_pw, set_cookie)

                    st = client.get_state()
                    self.assertEqual(st.status, 200)
                    MobileFeedClient.assert_no_cors(st)
                    self.assertEqual(client.get_images(norm_lib).status, 200)
                    self.assertEqual(
                        client.get_images(str(forbidden_dir).replace("\\", "/")).status,
                        403,
                    )
                finally:
                    ws.tracker.terminate(proc)
            finally:
                _restore_win32_credential(mobile_target, saved_mobile_cred)

            s_oracle = SettingsOracle(ws.app_data_dir)
            s_oracle.assert_no_temp_artifacts()
            s_oracle.assert_no_plaintext_secrets()
            self.assertNotIn(
                secret_pw,
                (ws.app_data_dir / "settings.json").read_text(encoding="utf-8"),
            )
            app_log = ws.app_data_dir / "app.log"
            if app_log.is_file():
                self.assertNotIn(secret_pw, app_log.read_text(encoding="utf-8", errors="replace"))

    @e2e_test(tier=3, area=("FA2", "FA3"))
    def test_t3_03_fa2_fa3_watcher_delta_and_keep_trash_undo_reconcile_db(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace(prefix="t3_03_") as ws:
            port = alloc_port()
            norm_lib = str(ws.library_dir).replace("\\", "/")
            (ws.app_data_dir / "settings.json").write_text(
                json.dumps(
                    {
                        "session": {"recentFolders": [norm_lib]},
                        "mobileServer": {
                            "enabled": True,
                            "port": port,
                            "localOnly": True,
                            "authorizedFolders": [norm_lib],
                        },
                    }
                ),
                encoding="utf-8",
            )

            keep_p = ws.library_dir / "keep_me.png"
            trash_p = ws.library_dir / "trash_me.png"
            unlink_p = ws.library_dir / "unlink_me.png"
            keep_p.write_bytes(make_a1111_png(positive="1girl, keep target"))
            trash_p.write_bytes(make_a1111_png(positive="1girl, undo_restore_target"))
            unlink_p.write_bytes(make_a1111_png(positive="1girl, stale_unlinked_prompt"))

            proc, _, _ = _spawn_gpui_and_wait(
                ws,
                gpui.path,
                [str(ws.library_dir)],
                min_db_rows=3,
                mobile_port=port,
            )
            db_path = ws.app_data_dir / ".image_manager_v3.db"
            try:
                client = MobileFeedClient("127.0.0.1", port)
                # 1. Watcher add + unlink delta
                (ws.library_dir / "live_jelly.png").write_bytes(
                    make_a1111_png(positive="1girl, bioluminescent_jellyfish, starry sky")
                )
                unlink_p.unlink()

                deadline = time.monotonic() + 12.0
                names: set[str] = set()
                while time.monotonic() < deadline:
                    resp = client.get_images(norm_lib)
                    if resp.status == 200:
                        names = {it["name"] for it in resp.json().get("images", [])}
                        if "live_jelly.png" in names and "unlink_me.png" not in names:
                            break
                    time.sleep(0.2)
                self.assertIn("live_jelly.png", names)
                self.assertNotIn("unlink_me.png", names)

                # Wait for desktop watcher + RESCAN_SETTLE to reconcile SQLite + FTS5
                db_deadline = time.monotonic() + 12.0
                fts_ready = False
                unlink_pruned = False
                while time.monotonic() < db_deadline:
                    try:
                        with SqliteV3Oracle(db_path, timeout=1.0) as poll_oracle:
                            fts_hits = {
                                r["name"]
                                for r in poll_oracle.query_fts("bioluminescent_jellyfish")
                            }
                            db_names = {
                                r["name"]
                                for r in poll_oracle.conn.execute(
                                    "SELECT name FROM images"
                                ).fetchall()
                            }
                            fts_ready = "live_jelly.png" in fts_hits
                            unlink_pruned = "unlink_me.png" not in db_names
                            if fts_ready and unlink_pruned:
                                break
                    except Exception:
                        pass
                    time.sleep(0.15)
                self.assertTrue(
                    fts_ready,
                    "Timed out waiting for watcher FTS5 indexing of live_jelly.png",
                )
                self.assertTrue(
                    unlink_pruned,
                    "Timed out waiting for watcher DB pruning of unlink_me.png",
                )

                # 2. Keep + Trash + Undo reconciliation
                self.assertEqual(client.post_action("keep", path=str(keep_p).replace("\\", "/")).status, 200)
                self.assertTrue((ws.library_dir / "_Keep" / "keep_me.png").is_file())

                norm_trash = str(trash_p).replace("\\", "/")
                self.assertEqual(client.post_action("trash", path=norm_trash).status, 200)
                self.assertTrue((ws.library_dir / "_Trash" / "trash_me.png").is_file())
                self.assertEqual(
                    client.post_action("undo", path=norm_trash, prev_action="trash").status,
                    200,
                )
                self.assertTrue(trash_p.is_file())

                # Ensure Keep/Trash/Undo DB updates are committed/settled before terminate
                keep_dst_norm = f"{norm_lib}/_Keep/keep_me.png"
                settle_deadline = time.monotonic() + 10.0
                settled = False
                while time.monotonic() < settle_deadline:
                    try:
                        with SqliteV3Oracle(db_path, timeout=1.0) as poll_oracle:
                            paths = {
                                r["path"]
                                for r in poll_oracle.conn.execute(
                                    "SELECT path FROM images"
                                ).fetchall()
                            }
                            if (
                                keep_dst_norm in paths
                                and f"{norm_lib}/keep_me.png" not in paths
                                and norm_trash in paths
                                and f"{norm_lib}/_Trash/trash_me.png" not in paths
                            ):
                                settled = True
                                break
                    except Exception:
                        pass
                    time.sleep(0.1)
                self.assertTrue(
                    settled,
                    "Timed out waiting for Keep/Trash/Undo DB reconciliation before terminate",
                )
            finally:
                ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_path) as oracle:
                oracle.assert_v3_schema()
                oracle.assert_normalized_paths()
                oracle.assert_no_orphans()

                fts_names = {r["name"] for r in oracle.query_fts("bioluminescent_jellyfish")}
                self.assertEqual(fts_names, {"live_jelly.png"})
                lib_names = {
                    r["name"]
                    for r in oracle.conn.execute(
                        "SELECT name FROM images WHERE folder = ? COLLATE NOCASE",
                        (norm_lib,),
                    ).fetchall()
                }
                self.assertNotIn("unlink_me.png", lib_names)
                self.assertNotIn("keep_me.png", lib_names)
                self.assertIn("trash_me.png", lib_names)
                self.assertIn("live_jelly.png", lib_names)

                all_paths = {
                    r["path"] for r in oracle.conn.execute("SELECT path FROM images").fetchall()
                }
                self.assertIn(f"{norm_lib}/_Keep/keep_me.png", all_paths)
                self.assertIn(f"{norm_lib}/trash_me.png", all_paths)
                self.assertIn(f"{norm_lib}/live_jelly.png", all_paths)
                self.assertNotIn(f"{norm_lib}/keep_me.png", all_paths)
                self.assertNotIn(f"{norm_lib}/unlink_me.png", all_paths)

    @e2e_test(tier=3, area=("FA2", "FA4"))
    def test_t3_04_fa2_fa4_trailing_itxt_webp_exif_korean_graph_to_fts5_similarity(self) -> None:
        reg = TargetRegistry()
        gpui = reg.require("gpui-app")
        reg.require("comfy-core")
        cargo = reg.require("cargo")
        assert gpui.path is not None and cargo.path is not None

        with TempWorkspace(prefix="t3_04_") as ws:
            rare_tag = "obsidian_lantern"
            (ws.library_dir / "trailing_ko.png").write_bytes(
                make_trailing_chunk_png(
                    positive=f"1girl, 한글_야경, {rare_tag}",
                    chunk_type="iTXt",
                )
            )
            (ws.library_dir / "sym_exif.webp").write_bytes(
                make_webp(
                    64,
                    48,
                    workflow='{"nodes":[{"id":1,"type":"KSampler"}]}',
                    prompt='{"1":{"class_type":"KSampler"}}',
                    parameters=f"1girl, {rare_tag}, silver hair\nNegative prompt: lowres\nSteps: 20, Size: 64x48",
                )
            )
            (ws.library_dir / "korean_graph.png").write_bytes(
                make_comfy_png(
                    positive=f"1girl, 별빛, {rare_tag}",
                    negative="blurry",
                    korean_titles=True,
                    include_parameters=False,
                )
            )
            for idx in range(2):
                (ws.library_dir / f"filler_{idx}.png").write_bytes(
                    make_a1111_png(positive="1girl, solo, blue eyes")
                )

            proc, _, _ = _spawn_gpui_and_wait(
                ws, gpui.path, [str(ws.library_dir)], min_db_rows=5
            )
            ws.tracker.terminate(proc)

            db_path = ws.app_data_dir / ".image_manager_v3.db"
            with SqliteV3Oracle(db_path) as oracle:
                oracle.assert_v3_schema()
                oracle.assert_normalized_paths()
                oracle.assert_batch_keys()
                oracle.assert_no_orphans()

                fts_names = {r["name"] for r in oracle.query_fts(rare_tag)}
                self.assertEqual(
                    fts_names,
                    {"trailing_ko.png", "sym_exif.webp", "korean_graph.png"},
                )
                tc_row = oracle.conn.execute(
                    "SELECT count FROM tag_counts WHERE tag = ? COLLATE NOCASE",
                    (rare_tag,),
                ).fetchone()
                self.assertIsNotNone(tc_row)
                self.assertEqual(int(tc_row["count"]), 3)

            norm_lib = str(ws.library_dir).replace("\\", "/")
            probe_rs = f"""
use comfy_core::db::DB;
use std::path::Path;

fn main() {{
    let db = DB::open(Path::new({json.dumps(str(db_path))})).unwrap();
    let candidates = db.search_similar_candidates(
        &[{json.dumps(norm_lib)}.to_string()],
        &[{json.dumps(rare_tag)}.to_string()],
    ).unwrap();
    let names: Vec<String> = candidates.into_iter().map(|i| i.name).collect();
    println!("{{}}", serde_json::to_string(&names).unwrap());
}}
"""
            similar = _run_comfy_probe(ws, cargo.path, probe_rs)
            self.assertEqual(
                set(similar),
                {"trailing_ko.png", "sym_exif.webp", "korean_graph.png"},
            )

    @e2e_test(tier=3, area=("FA3", "FA4"))
    def test_t3_05_fa3_fa4_shrink_crop_convert_with_trash_exclusion_and_thumb_invalidation(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace(prefix="t3_05_") as ws:
            root_queue = ws.library_dir / "queue_root.png"
            trash_dir = ws.library_dir / "_Trash"
            trash_dir.mkdir(parents=True, exist_ok=True)
            trash_queue = trash_dir / "ignored.png"
            textured = ws.library_dir / "textured.png"

            root_bytes = make_text_queue_png(
                queue_lines=400,
                active_idx=3,
                positive="1girl, lantern, starry sky",
            )
            trash_bytes = make_text_queue_png(
                queue_lines=400,
                active_idx=2,
                positive="1girl, ignored trash",
            )
            root_queue.write_bytes(root_bytes)
            trash_queue.write_bytes(trash_bytes)
            textured.write_bytes(_make_textured_comfy_png("1girl, 별빛, silver hair"))

            old_mtime = 1_680_000_000.0
            os.utime(root_queue, (old_mtime, old_mtime))
            before_insp = ImageOracle.parse_png(root_queue)
            before_size = root_queue.stat().st_size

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
            for cmd_name in ("shrink", "batch-crop", "convert"):
                self.assertIn(cmd_name, help_out, f"Missing CLI subcommand {cmd_name} in --help")

            # 1. Shrink skips _Trash and preserves IDAT + mtime on root
            sh_proc = subprocess.run(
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
            self.assertEqual(sh_proc.returncode, 0, sh_proc.stderr)
            after_insp = ImageOracle.parse_png(root_queue)
            after_insp.assert_text_queue_shrunk("1girl, lantern, starry sky")
            self.assertLess(root_queue.stat().st_size, before_size)
            self.assertEqual(after_insp.idat_sha256, before_insp.idat_sha256)
            ImageOracle.assert_mtime_preserved(root_queue, old_mtime)
            self.assertEqual(trash_queue.read_bytes(), trash_bytes)

            # 2. Batch Crop OOB 96x96 + Convert to WebP
            crop_out = ws.output_dir / "crop"
            webp_out = ws.output_dir / "webp"
            crop_out.mkdir(parents=True, exist_ok=True)
            webp_out.mkdir(parents=True, exist_ok=True)

            cr_proc = subprocess.run(
                [
                    str(gpui.path),
                    "batch-crop",
                    "--input",
                    str(textured),
                    "--output-dir",
                    str(crop_out),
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
            self.assertEqual(cr_proc.returncode, 0, cr_proc.stderr)
            cropped = _find_crop_output(textured, crop_out)
            ImageOracle.assert_dimensions(cropped, 96, 96)

            cv_proc = subprocess.run(
                [
                    str(gpui.path),
                    "convert",
                    "--input",
                    str(textured),
                    "--output-dir",
                    str(webp_out),
                    "--format",
                    "webp",
                    "--quality",
                    "100",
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
            self.assertEqual(cv_proc.returncode, 0, cv_proc.stderr)
            webp_insp = ImageOracle.parse_webp(webp_out / "textured.webp")
            self.assertIsNotNone(webp_insp.exif)
            assert webp_insp.exif is not None
            self.assertIn("별빛", webp_insp.exif.parameters)

            # 3. Thumbnail serving + mtime invalidation + zero .part leftovers
            port = alloc_port()
            norm_lib = str(ws.library_dir).replace("\\", "/")
            (ws.app_data_dir / "settings.json").write_text(
                json.dumps(
                    {
                        "session": {"recentFolders": [norm_lib]},
                        "mobileServer": {
                            "enabled": True,
                            "port": port,
                            "localOnly": True,
                            "authorizedFolders": [norm_lib],
                        },
                    }
                ),
                encoding="utf-8",
            )
            proc, _, _ = _spawn_gpui_and_wait(
                ws,
                gpui.path,
                [str(ws.library_dir)],
                min_db_rows=2,
                mobile_port=port,
            )
            try:
                client = MobileFeedClient("127.0.0.1", port)
                norm_root_q = str(root_queue).replace("\\", "/")
                t1 = client.get_thumb(norm_root_q, size=64)
                self.assertEqual(t1.status, 200)
                j1 = ImageOracle.parse_jpeg(t1.body)
                self.assertEqual((j1.width, j1.height), (64, 64))

                root_queue.write_bytes(make_png(128, 64, color=(200, 180, 40, 255)))
                new_mtime = time.time() + 10.0
                os.utime(root_queue, (new_mtime, new_mtime))
                t2 = client.get_thumb(norm_root_q, size=64)
                self.assertEqual(t2.status, 200)
                j2 = ImageOracle.parse_jpeg(t2.body)
                self.assertEqual((j2.width, j2.height), (64, 32))
            finally:
                ws.tracker.terminate(proc)

            self.assertEqual([p for p in ws.root.rglob("*.part") if p.is_file()], [])

    @e2e_test(tier=3, area=("FA2", "FA9"))
    def test_t3_06_fa2_fa9_gpui_batch_compare_grouping_and_diff_state(self) -> None:
        reg = TargetRegistry()
        gpui = reg.require("gpui-app")
        cargo = reg.require("cargo")
        assert gpui.path is not None and cargo.path is not None

        with TempWorkspace(prefix="t3_06_") as ws:
            norm_lib = str(ws.library_dir).replace("\\", "/")
            (ws.app_data_dir / "settings.json").write_text(
                json.dumps(
                    {
                        "session": {"recentFolders": [norm_lib]},
                        "viewer": {"viewMode": "Compare", "compareFollow": True},
                    }
                ),
                encoding="utf-8",
            )
            (ws.library_dir / "batch_a_1.png").write_bytes(
                make_a1111_png(positive="1girl, alpha batch, silver hair", steps=20, seed=101, width=64, height=64)
            )
            (ws.library_dir / "batch_a_2.png").write_bytes(
                make_a1111_png(positive="1girl, alpha batch, silver hair", steps=30, seed=202, width=96, height=48)
            )
            (ws.library_dir / "batch_b_1.png").write_bytes(
                make_a1111_png(positive="1boy, beta batch, knight", steps=24, seed=303, width=48, height=48)
            )
            (ws.library_dir / "batch_b_2.png").write_bytes(
                make_a1111_png(positive="1boy, beta batch, knight", steps=36, seed=404, width=80, height=80)
            )

            proc, _, _ = _spawn_gpui_and_wait(
                ws, gpui.path, [str(ws.library_dir)], min_db_rows=4
            )
            ws.tracker.terminate(proc)

            with SqliteV3Oracle(ws.app_data_dir / ".image_manager_v3.db") as oracle:
                oracle.assert_v3_schema()
                oracle.assert_batch_keys()
                oracle.assert_no_orphans()
                rows = {
                    r["name"]: dict(r)
                    for r in oracle.conn.execute(
                        "SELECT name, batch_key, steps, seed, width, height FROM images"
                    ).fetchall()
                }
                self.assertNotEqual(rows["batch_a_1.png"]["batch_key"], 0)
                self.assertEqual(rows["batch_a_1.png"]["batch_key"], rows["batch_a_2.png"]["batch_key"])
                self.assertEqual(rows["batch_b_1.png"]["batch_key"], rows["batch_b_2.png"]["batch_key"])
                self.assertNotEqual(rows["batch_a_1.png"]["batch_key"], rows["batch_b_1.png"]["batch_key"])
                self.assertEqual(rows["batch_a_1.png"]["steps"], 20)
                self.assertEqual(rows["batch_a_2.png"]["steps"], 30)
                raw_cnt = oracle.conn.execute("SELECT COUNT(*) FROM image_raw").fetchone()[0]
                self.assertEqual(raw_cnt, 4)

            _run_cargo_gpui_filtered(self, ws, cargo.path, "compare")
            _run_cargo_gpui_filtered(self, ws, cargo.path, "view")

    @e2e_test(tier=3, area=("FA3", "FA9"))
    def test_t3_07_fa3_fa9_gpui_triage_folder_actions_and_modal_shortcut_guards(self) -> None:
        reg = TargetRegistry()
        gpui = reg.require("gpui-app")
        cargo = reg.require("cargo")
        assert gpui.path is not None and cargo.path is not None

        with TempWorkspace(prefix="t3_07_") as ws:
            norm_lib = str(ws.library_dir).replace("\\", "/")
            (ws.app_data_dir / "settings.json").write_text(
                json.dumps(
                    {
                        "session": {"recentFolders": [norm_lib]},
                        "viewer": {
                            "viewMode": "Triage",
                            "shortcuts": {
                                "keep": "k",
                                "delete": "Delete",
                                "compare": "c",
                                "search": "/",
                            },
                        },
                    }
                ),
                encoding="utf-8",
            )
            (ws.library_dir / "knight").mkdir()
            (ws.library_dir / "hero.png").write_bytes(make_a1111_png(positive="1boy, knight, armor"))
            (ws.library_dir / "sfw.png").write_bytes(make_a1111_png(positive="1girl, solo", negative="nsfw"))
            (ws.library_dir / "explicit.png").write_bytes(make_a1111_png(positive="1girl, nsfw, nude"))

            proc, _, _ = _spawn_gpui_and_wait(
                ws, gpui.path, [str(ws.library_dir)], min_db_rows=3
            )
            ws.tracker.terminate(proc)

            # Startup in Triage mode must never auto-move files without confirmation
            self.assertFalse((ws.library_dir / "_Keep").exists())
            self.assertFalse((ws.library_dir / "_Trash").exists())
            for name in ("hero.png", "sfw.png", "explicit.png"):
                self.assertTrue((ws.library_dir / name).is_file())

            # Probe comfy-core::nsfw plan_nsfw_moves contract + run GPUI move-nsfw CLI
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
            self.assertEqual(nsfw_proc.returncode, 0, nsfw_proc.stderr)
            self.assertTrue((ws.library_dir / "nsfw" / "explicit.png").is_file())
            self.assertTrue((ws.library_dir / "sfw.png").is_file())

            _run_cargo_gpui_filtered(self, ws, cargo.path, "shortcut")
            _run_cargo_gpui_filtered(self, ws, cargo.path, "dialog")

    @e2e_test(tier=3, area=("FA4", "FA9"))
    def test_t3_08_fa4_fa9_gpui_masonry_gpu_texture_lru_and_unicode_ime(self) -> None:
        reg = TargetRegistry()
        gpui = reg.require("gpui-app")
        cargo = reg.require("cargo")
        assert gpui.path is not None and cargo.path is not None

        with TempWorkspace(prefix="t3_08_") as ws:
            poc_json = ws.temp_dir / "poc.json"
            poc_proc = subprocess.run(
                [str(gpui.path), "--poc-verify", "--json-out", str(poc_json)],
                cwd=str(ws.repo_root),
                env=ws.env(),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=60,
                check=False,
            )
            self.assertEqual(
                poc_proc.returncode,
                0,
                f"gpui-app --poc-verify failed:\n{poc_proc.stdout}\n{poc_proc.stderr}",
            )
            self.assertTrue(poc_json.is_file(), "Missing PoC verification JSON report")
            report = json.loads(poc_json.read_text(encoding="utf-8"))
            self.assertTrue(report.get("all_passed"), f"PoC gate failed: {report}")

            ko_dir = ws.unicode_dir("한글_라이브러리/별빛")
            (ko_dir / "별빛_01.png").write_bytes(
                make_a1111_png(positive="1girl, 별빛 밤하늘, 한글 IME", chunk_type="iTXt")
            )
            proc, _, stderr_log = _spawn_gpui_and_wait(
                ws, gpui.path, [str(ko_dir)], min_db_rows=1
            )
            ws.tracker.terminate(proc)
            stderr_txt = stderr_log.read_text(encoding="utf-8", errors="replace")
            self.assertNotIn("panicked at", stderr_txt.lower(), stderr_txt)

            with SqliteV3Oracle(ws.app_data_dir / ".image_manager_v3.db") as oracle:
                oracle.assert_v3_schema()
                oracle.assert_normalized_paths()

            _run_cargo_gpui_filtered(self, ws, cargo.path, "masonry")
