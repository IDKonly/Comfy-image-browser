"""Tier 1 E2E tests for FA1: Unified Config, Keychain Secrets & Legacy Migration."""

from __future__ import annotations

import ctypes
import ctypes.wintypes as wintypes
import json
import os
import shutil
import subprocess
import time
import unittest
from pathlib import Path

from tests.e2e.fixtures.generator import make_a1111_png
from tests.e2e.lib.oracles import MobileFeedClient, SettingsOracle
from tests.e2e.lib.targets import TargetRegistry
from tests.e2e.lib.workspace import TempWorkspace, alloc_port, e2e_test


def _cargo_env(ws: TempWorkspace, extra: dict[str, str] | None = None) -> dict[str, str]:
    return ws.cargo_env(extra)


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
            '[package]\nname = "e2e_fa1_probe"\nversion = "0.1.0"\nedition = "2021"\n\n'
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
    # CRED_TYPE_GENERIC = 1; ignore ERROR_NOT_FOUND (1168)
    advapi32.CredDeleteW(target_name, 1, 0)


def _wait_for_paths(
    paths: tuple[Path, ...],
    proc: subprocess.Popen[bytes],
    *,
    timeout: float = 15.0,
) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if all(p.is_file() and p.stat().st_size > 0 for p in paths):
            return
        rc = proc.poll()
        if rc is not None and rc != 0:
            raise AssertionError(
                f"gpui-app exited unexpectedly with code {rc} before creating {[str(p) for p in paths]}"
            )
        time.sleep(0.1)
    missing = [str(p) for p in paths if not p.is_file()]
    raise AssertionError(f"Timed out waiting for files {missing}")


def _spawn_gpui(
    ws: TempWorkspace,
    gpui_path: Path,
    args: list[str] | None = None,
    *,
    extra_env: dict[str, str] | None = None,
) -> tuple[subprocess.Popen[bytes], Path, Path]:
    stdout_log = ws.temp_dir / f"gpui_stdout_{time.monotonic_ns()}.log"
    stderr_log = ws.temp_dir / f"gpui_stderr_{time.monotonic_ns()}.log"
    out_f = stdout_log.open("wb")
    err_f = stderr_log.open("wb")
    try:
        proc = ws.spawn(
            [str(gpui_path), *(args or [])],
            cwd=ws.repo_root,
            env=ws.env(extra_env),
            stdout=out_f,
            stderr=err_f,
        )
    finally:
        out_f.close()
        err_f.close()
    return proc, stdout_log, stderr_log


@e2e_test(tier=1, area="FA1")
class TestFa1ConfigSecrets(unittest.TestCase):
    """Happy-path opaque-box tests for unified settings.json, migration, and Keychain."""

    def test_t1_fa1_01_unified_settings_json_atomic_persistence_and_app_log(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            repo_app_log = ws.repo_root / "app.log"
            before_repo_log_mtime = (
                repo_app_log.stat().st_mtime if repo_app_log.exists() else None
            )

            proc, _, stderr_log = _spawn_gpui(ws, gpui.path, [str(ws.library_dir)])
            settings_path = ws.app_data_dir / "settings.json"
            app_log_path = ws.app_data_dir / "app.log"
            _wait_for_paths((settings_path, app_log_path), proc, timeout=20.0)
            ws.tracker.terminate(proc)

            stderr_text = stderr_log.read_text(encoding="utf-8", errors="replace")
            self.assertNotIn("panic", stderr_text.lower(), stderr_text)

            oracle = SettingsOracle(ws.app_data_dir)
            oracle.assert_no_temp_artifacts()
            oracle.assert_no_plaintext_secrets()
            oracle.assert_has_keys(
                "version",
                "migratedSources",
                "session",
                "viewer",
                "mobileServer",
                "nas",
                "workshop",
                "classifier",
                "pipeline",
                "recombiner",
                "aiComposer",
                "batchCrop",
            )
            self.assertIsInstance(oracle.data["session"].get("recentFolders"), list)
            self.assertIsInstance(oracle.data["workshop"].get("filter"), dict)

            self.assertTrue(app_log_path.is_file(), "Expected app.log in app_data_dir")
            if before_repo_log_mtime is None:
                self.assertFalse(
                    repo_app_log.exists(),
                    "app.log must not be created in repo root CWD",
                )
            else:
                self.assertEqual(
                    repo_app_log.stat().st_mtime,
                    before_repo_log_mtime,
                    "Repo root app.log must not be modified when COMFYVIEW_APP_DATA_DIR is set",
                )

    def test_t1_fa1_02_legacy_migration_once_preserves_newer_settings_json(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            # Matches `crates/comfy-core/src/settings.rs` LegacyBackendSettings & WorkshopFilter (snake_case)
            legacy_settings = {
                "workshop_filter": {
                    "exact_match": ["masterpiece", "best quality"],
                    "partial_match": ["lowres"],
                    "exceptions": ["best quality"],
                },
                "workshop_filter_saved_at": 1_700_000_000,
                "subsets": [
                    {
                        "id": 1,
                        "name": "favorites",
                        "keywords": ["1girl", "silver hair"],
                        "excludeKeywords": [],
                    }
                ],
                "wordGroups": [
                    {
                        "id": 2,
                        "name": "lighting",
                        "words": ["dramatic lighting"],
                    }
                ],
                "last_preset": "moonlit",
                "recent_crop_ratios": [[1, 1], [3, 4]],
            }
            (ws.app_data_dir / ".settings.json").write_text(
                json.dumps(legacy_settings, ensure_ascii=False), encoding="utf-8"
            )
            exact_txt = ws.app_data_dir / "default_exact_exclusion.txt"
            exact_txt.write_text("masterpiece\nbest quality\n", encoding="utf-8")

            presets_dir = ws.app_data_dir / "classifier_presets"
            presets_dir.mkdir(parents=True, exist_ok=True)
            (presets_dir / "custom_preset.json").write_text(
                json.dumps(
                    {
                        "subsets": [
                            {
                                "id": 10,
                                "name": "preset_sub",
                                "keywords": ["1girl"],
                                "excludeKeywords": [],
                            }
                        ],
                        "wordGroups": [
                            {
                                "id": 20,
                                "name": "preset_wg",
                                "words": ["soft sunlight"],
                            }
                        ],
                        "registers": [],
                    },
                    ensure_ascii=False,
                ),
                encoding="utf-8",
            )

            proc1, _, _ = _spawn_gpui(ws, gpui.path, [str(ws.library_dir)])
            settings_path = ws.app_data_dir / "settings.json"
            _wait_for_paths((settings_path,), proc1, timeout=20.0)
            ws.tracker.terminate(proc1)

            oracle1 = SettingsOracle(ws.app_data_dir)
            oracle1.assert_no_temp_artifacts()
            oracle1.assert_no_plaintext_secrets()
            self.assertTrue(
                oracle1.data.get("migratedSources", {}).get("backendLegacyV1"),
                "Expected migratedSources.backendLegacyV1 == True after legacy migration",
            )
            exact_match = oracle1.data.get("workshop", {}).get("filter", {}).get("exact_match", [])
            self.assertIn("masterpiece", exact_match)
            self.assertIn("best quality", exact_match)
            self.assertIn("custom_preset", oracle1.data.get("classifier", {}).get("presets", {}))
            self.assertEqual(oracle1.data.get("batchCrop", {}).get("recentRatios"), [[1, 1], [3, 4]])

            # Mutate settings.json AND legacy .txt on disk -> 1-time migration must NOT overwrite
            norm_lib = str(ws.library_dir).replace("\\", "/")
            updated = dict(oracle1.data)
            updated["session"] = dict(updated.get("session", {}))
            updated["session"]["recentFolders"] = [norm_lib]
            updated["workshop"] = dict(updated.get("workshop", {}))
            updated["workshop"]["threshold"] = 0.91
            settings_path.write_text(
                json.dumps(updated, indent=2, ensure_ascii=False), encoding="utf-8"
            )
            exact_txt.write_text("should_not_re_migrate\n", encoding="utf-8")

            proc2, _, _ = _spawn_gpui(ws, gpui.path, [str(ws.library_dir)])
            time.sleep(1.2)
            ws.tracker.terminate(proc2)

            oracle2 = SettingsOracle(ws.app_data_dir)
            oracle2.assert_no_temp_artifacts()
            self.assertAlmostEqual(
                float(oracle2.data.get("workshop", {}).get("threshold", 0.0)),
                0.91,
                places=2,
            )
            self.assertIn(norm_lib, oracle2.data.get("session", {}).get("recentFolders", []))
            self.assertNotIn(
                "should_not_re_migrate",
                oracle2.data.get("workshop", {}).get("filter", {}).get("exact_match", []),
            )

    def test_t1_fa1_03_os_keychain_secret_isolation_zero_plaintext_in_settings(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        comfy_core = TargetRegistry().require("comfy-core")
        cargo = TargetRegistry().require("cargo")
        assert gpui.path is not None and comfy_core.path is not None and cargo.path is not None

        test_account = f"e2e_test_mobile_{os.getpid()}"
        secret_value = "E2E_Secret_Pass_9876!"
        mobile_target = "mobile_server_password.com.comfyview.app"
        saved_mobile_cred = _read_win32_credential(mobile_target)
        # keyring v2 on Windows creates target names as "{user}.{service}"
        self.addCleanup(_delete_win32_credential, f"{test_account}.com.comfyview.app")
        self.addCleanup(_restore_win32_credential, mobile_target, saved_mobile_cred)

        with TempWorkspace() as ws:
            port = alloc_port()
            norm_lib = str(ws.library_dir).replace("\\", "/")
            settings_path = ws.app_data_dir / "settings.json"
            settings_path.write_text(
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

            # 1. Exercise SecretStore (MemoryKeyringBackend + OsKeyringBackend) and set mobile password
            probe_rs = f"""
use comfy_core::secrets::{{MemoryKeyringBackend, SecretStore}};
use std::sync::Arc;

fn main() {{
    let mem = SecretStore::with_backend(Arc::new(MemoryKeyringBackend::new()));
    mem.set_mobile_password({json.dumps(secret_value)}).unwrap();
    assert_eq!(mem.get_mobile_password().unwrap().as_deref(), Some({json.dumps(secret_value)}));
    mem.set_mobile_password("").unwrap();
    assert_eq!(mem.get_mobile_password().unwrap(), None);

    let os_store = SecretStore::os();
    os_store.set_secret({json.dumps(test_account)}, {json.dumps(secret_value)}).unwrap();
    assert_eq!(os_store.get_secret({json.dumps(test_account)}).unwrap().as_deref(), Some({json.dumps(secret_value)}));
    os_store.delete_secret({json.dumps(test_account)}).unwrap();
    assert_eq!(os_store.get_secret({json.dumps(test_account)}).unwrap(), None);

    os_store.set_mobile_password({json.dumps(secret_value)}).unwrap();
    println!("{{}}", "{{\\"ok\\": true}}");
}}
"""
            try:
                res = _run_comfy_probe(ws, cargo.path, probe_rs)
                self.assertTrue(res.get("ok"))

                proc, _, _ = _spawn_gpui(ws, gpui.path, [str(ws.library_dir)])
                try:
                    _wait_for_paths((settings_path,), proc, timeout=20.0)
                    client = MobileFeedClient("127.0.0.1", port)
                    deadline = time.monotonic() + 15.0
                    unauth_status = None
                    while time.monotonic() < deadline:
                        try:
                            unauth_status = client.get_state().status
                            break
                        except Exception:
                            time.sleep(0.15)
                    self.assertEqual(
                        unauth_status,
                        401,
                        f"Expected 401 when mobile password is set in Keychain, got {unauth_status}",
                    )
                    self.assertEqual(client.login("wrong-password-xyz").status, 401)
                    login_resp = client.login(secret_value)
                    self.assertEqual(login_resp.status, 303)
                    self.assertIsNotNone(client.cookie)
                    self.assertEqual(client.get_state().status, 200)
                finally:
                    ws.tracker.terminate(proc)
            finally:
                _restore_win32_credential(mobile_target, saved_mobile_cred)
                _delete_win32_credential(f"{test_account}.com.comfyview.app")

            oracle = SettingsOracle(ws.app_data_dir)
            oracle.assert_no_temp_artifacts()
            oracle.assert_no_plaintext_secrets()
            raw_settings = settings_path.read_text(encoding="utf-8")
            self.assertNotIn(secret_value, raw_settings)
            app_log = ws.app_data_dir / "app.log"
            if app_log.is_file():
                self.assertNotIn(secret_value, app_log.read_text(encoding="utf-8", errors="replace"))

    def test_t1_fa1_04_shortcut_config_persistence_and_legacy_stripping(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        comfy_core = TargetRegistry().require("comfy-core")
        cargo = TargetRegistry().require("cargo")
        assert gpui.path is not None and comfy_core.path is not None and cargo.path is not None

        with TempWorkspace() as ws:
            norm_lib = str(ws.library_dir).replace("\\", "/")
            probe_appdata = ws.root / "probe_appdata"
            probe_appdata.mkdir(parents=True, exist_ok=True)
            frontend_payload = {
                "comfy-image-browser-storage": {
                    "state": {
                        "recentFolders": [norm_lib],
                        "shortcuts": {
                            "keep": "k",
                            "delete": "Delete",
                            "twitter": "Ctrl+Shift+T",
                        },
                        "twitterSettings": {"enabled": True, "handle": "@legacy", "apiKey": "x"},
                        "generatorPresets": [{"name": "old", "prompt": "1girl"}],
                        "generatorSettings": {"batchCount": 4},
                        "nasSettings": {"url": "http://nas:4882", "token": "leaked-nas-token"},
                    }
                }
            }
            payload_path = ws.temp_dir / "frontend_payload.json"
            payload_path.write_text(json.dumps(frontend_payload), encoding="utf-8")

            probe_rs = f"""
use comfy_core::secrets::{{MemoryKeyringBackend, SecretStore}};
use comfy_core::settings::SettingsStore;
use std::path::Path;
use std::sync::Arc;

fn main() {{
    let secrets = SecretStore::with_backend(Arc::new(MemoryKeyringBackend::new()));
    let app_data = Path::new({json.dumps(str(probe_appdata))});
    let store = SettingsStore::load_or_init(app_data, &[], &secrets).unwrap();
    let raw = std::fs::read_to_string({json.dumps(str(payload_path))}).unwrap();
    let payload: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let migrated = store.migrate_frontend_state(payload).unwrap();
    assert!(migrated.migrated_sources.frontend_localstorage_v1);
    assert_eq!(migrated.viewer.shortcuts.keep, "k");
    assert_eq!(migrated.viewer.shortcuts.delete, "Delete");
    println!("{{}}", "{{\\"ok\\": true}}");
}}
"""
            probe_res = _run_comfy_probe(ws, cargo.path, probe_rs)
            self.assertTrue(probe_res.get("ok"))

            probe_oracle = SettingsOracle(probe_appdata)
            probe_oracle.assert_no_temp_artifacts()
            probe_oracle.assert_no_plaintext_secrets()
            self.assertNotIn("twitterSettings", probe_oracle.data)
            self.assertNotIn("generatorPresets", probe_oracle.data)
            self.assertNotIn("generatorSettings", probe_oracle.data)
            self.assertNotIn("token", probe_oracle.data.get("nas", {}))
            p_shortcuts = probe_oracle.data.get("viewer", {}).get("shortcuts", {})
            self.assertNotIn("twitter", p_shortcuts)
            self.assertEqual(p_shortcuts.get("keep"), "k")
            self.assertEqual(p_shortcuts.get("delete"), "Delete")

            # Also verify gpui-app launch with backend .settings.json produces clean AppSettings
            (ws.app_data_dir / ".settings.json").write_text(
                json.dumps({"workshop_threshold": 0.65}), encoding="utf-8"
            )
            proc, _, _ = _spawn_gpui(ws, gpui.path, [str(ws.library_dir)])
            settings_path = ws.app_data_dir / "settings.json"
            _wait_for_paths((settings_path,), proc, timeout=20.0)
            ws.tracker.terminate(proc)

            oracle = SettingsOracle(ws.app_data_dir)
            oracle.assert_no_plaintext_secrets()
            self.assertNotIn("twitterSettings", oracle.data)
            self.assertNotIn("generatorPresets", oracle.data)
            self.assertNotIn("generatorSettings", oracle.data)
            self.assertNotIn("token", oracle.data.get("nas", {}))
            shortcuts = oracle.data.get("viewer", {}).get("shortcuts", {})
            self.assertIsInstance(shortcuts, dict)
            self.assertNotIn("twitter", shortcuts)
            self.assertEqual(shortcuts.get("keep"), "k")
            self.assertEqual(shortcuts.get("delete"), "Delete")

    def test_t1_fa1_05_shared_schema_and_unicode_recent_folders_normalized(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            ko_dir = ws.unicode_dir("한글_라이브러리/별빛 세트")
            (ko_dir / "별빛_01.png").write_bytes(
                make_a1111_png(positive="1girl, 별빛 밤하늘", chunk_type="iTXt")
            )
            expected_norm = str(ko_dir).replace("\\", "/")

            proc1, _, _ = _spawn_gpui(ws, gpui.path, [str(ko_dir)])
            settings_path = ws.app_data_dir / "settings.json"
            try:
                _wait_for_paths((settings_path,), proc1, timeout=20.0)
                recent_deadline = time.monotonic() + 10.0
                last_recent: object = None
                while time.monotonic() < recent_deadline:
                    try:
                        data = json.loads(settings_path.read_text(encoding="utf-8"))
                        recent = data.get("session", {}).get("recentFolders", [])
                        last_recent = recent
                        if isinstance(recent, list) and expected_norm in recent:
                            break
                    except (OSError, json.JSONDecodeError):
                        pass
                    rc = proc1.poll()
                    if rc is not None and rc != 0:
                        raise AssertionError(
                            f"gpui-app exited unexpectedly with code {rc} before persisting recentFolders"
                        )
                    time.sleep(0.05)
                else:
                    self.fail(
                        f"Timed out waiting for {expected_norm!r} in session.recentFolders; last={last_recent!r}"
                    )
            finally:
                ws.tracker.terminate(proc1)

            oracle1 = SettingsOracle(ws.app_data_dir)
            oracle1.assert_no_temp_artifacts()
            oracle1.assert_no_plaintext_secrets()
            recent = oracle1.data.get("session", {}).get("recentFolders", [])
            self.assertIsInstance(recent, list)
            for item in recent:
                self.assertNotIn("\\", str(item), f"Unnormalized backslash in recentFolders: {item!r}")
            self.assertIn(expected_norm, recent)

            # Relaunch and ensure UTF-8 Korean recentFolders survive reload intact
            proc2, _, _ = _spawn_gpui(ws, gpui.path)
            time.sleep(1.0)
            ws.tracker.terminate(proc2)

            oracle2 = SettingsOracle(ws.app_data_dir)
            self.assertIn(expected_norm, oracle2.data.get("session", {}).get("recentFolders", []))
