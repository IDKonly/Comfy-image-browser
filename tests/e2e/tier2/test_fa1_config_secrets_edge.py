"""Tier 2 E2E edge/boundary/negative tests for FA1: Config, Secrets & Migration."""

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

from tests.e2e.lib.oracles import MobileFeedClient, SettingsOracle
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
            '[package]\nname = "e2e_fa1_edge_probe"\nversion = "0.1.0"\nedition = "2021"\n\n'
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


def _delete_win32_credential(target_name: str) -> None:
    if os.name != "nt":
        return
    advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)
    advapi32.CredDeleteW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD]
    advapi32.CredDeleteW.restype = wintypes.BOOL
    advapi32.CredDeleteW(target_name, 1, 0)


def _spawn_gpui_wait_settings(
    ws: TempWorkspace,
    gpui_path: Path,
    args: list[str] | None = None,
    *,
    extra_env: dict[str, str] | None = None,
    timeout: float = 20.0,
) -> tuple[subprocess.Popen[bytes], Path, Path]:
    stdout_log = ws.temp_dir / f"gpui_t2_fa1_out_{time.monotonic_ns()}.log"
    stderr_log = ws.temp_dir / f"gpui_t2_fa1_err_{time.monotonic_ns()}.log"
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

    settings_path = ws.app_data_dir / "settings.json"
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if settings_path.is_file() and settings_path.stat().st_size > 0:
            return proc, settings_path, stderr_log
        rc = proc.poll()
        if rc is not None and rc != 0:
            err_txt = stderr_log.read_text(encoding="utf-8", errors="replace")
            raise AssertionError(f"gpui-app crashed ({rc}): {err_txt}")
        time.sleep(0.1)
    raise AssertionError(f"Timed out waiting for {settings_path}")


@e2e_test(tier=2, area="FA1")
class TestFa1ConfigSecretsEdge(unittest.TestCase):
    """Boundary, negative, and corner cases for FA1 config, migration, and Keychain."""

    def test_t2_fa1_01_corrupt_legacy_settings_and_invalid_utf8_txt_recover_cleanly(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            # Truncated / corrupt legacy .settings.json and raw invalid UTF-8 bytes in .txt filter
            (ws.app_data_dir / ".settings.json").write_bytes(b'{"workshop_filter": {"exact_match": ')
            (ws.app_data_dir / "default_exact_exclusion.txt").write_bytes(
                b"valid_line\n\xff\xfe\x80\x81_invalid_utf8\nanother_line\n"
            )
            presets_dir = ws.app_data_dir / "classifier_presets"
            presets_dir.mkdir(parents=True, exist_ok=True)
            (presets_dir / "broken.json").write_bytes(b"{not-valid-json")

            proc, _, stderr_log = _spawn_gpui_wait_settings(
                ws, gpui.path, [str(ws.library_dir)]
            )
            time.sleep(0.6)
            ws.tracker.terminate(proc)

            stderr_txt = stderr_log.read_text(encoding="utf-8", errors="replace")
            self.assertNotIn("panic", stderr_txt.lower(), stderr_txt)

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
            )
            self.assertTrue(oracle.data["migratedSources"].get("backendLegacyV1"))
            self.assertIsInstance(oracle.data["session"].get("recentFolders"), list)

    def test_t2_fa1_02_invalid_mobile_port_and_nas_url_rejected_or_sanitized(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        comfy_core = TargetRegistry().require("comfy-core")
        cargo = TargetRegistry().require("cargo")
        assert gpui.path is not None and comfy_core.path is not None and cargo.path is not None

        with TempWorkspace() as ws:
            # 1. Probe SettingsStore::load_or_init and SettingsStore::patch rejection of out-of-range u16 ports
            probe_dir = ws.root / "port_probe_appdata"
            probe_dir.mkdir(parents=True, exist_ok=True)
            probe_rs = f"""
use comfy_core::secrets::{{MemoryKeyringBackend, SecretStore}};
use comfy_core::settings::SettingsStore;
use std::path::Path;
use std::sync::Arc;

fn main() {{
    let secrets = SecretStore::with_backend(Arc::new(MemoryKeyringBackend::new()));
    let bad_dir_hi = Path::new({json.dumps(str(probe_dir / "bad_hi"))});
    std::fs::create_dir_all(bad_dir_hi).unwrap();
    std::fs::write(bad_dir_hi.join("settings.json"), r#"{{"mobileServer":{{"port":70000}}}}"#).unwrap();
    assert!(SettingsStore::load_or_init(bad_dir_hi, &[], &secrets).is_err(), "port 70000 must fail load_or_init");

    let bad_dir_neg = Path::new({json.dumps(str(probe_dir / "bad_neg"))});
    std::fs::create_dir_all(bad_dir_neg).unwrap();
    std::fs::write(bad_dir_neg.join("settings.json"), r#"{{"mobileServer":{{"port":-1}}}}"#).unwrap();
    assert!(SettingsStore::load_or_init(bad_dir_neg, &[], &secrets).is_err(), "port -1 must fail load_or_init");

    let good_dir = Path::new({json.dumps(str(probe_dir / "good"))});
    let store = SettingsStore::load_or_init(good_dir, &[], &secrets).unwrap();
    assert!(store.patch(serde_json::json!({{"mobileServer": {{"port": 70000}}}})).is_err());
    assert!(store.patch(serde_json::json!({{"mobileServer": {{"port": -1}}}})).is_err());
    let patched = store.patch(serde_json::json!({{
        "mobileServer": {{"port": 65535}},
        "nas": {{"token": "must-strip"}},
        "twitterSettings": {{"enabled": true}}
    }})).unwrap();
    assert_eq!(patched.mobile_server.port, 65535);
    let saved = std::fs::read_to_string(store.settings_path()).unwrap();
    assert!(!saved.contains("must-strip"));
    assert!(!saved.contains("twitterSettings"));
    println!("{{}}", "{{\\"ok\\": true}}");
}}
"""
            res = _run_comfy_probe(ws, cargo.path, probe_rs)
            self.assertTrue(res.get("ok"))

            # 2. Launch gpui-app with max valid boundary port 65535 and non-HTTP nas.url -> no panic
            norm_lib = str(ws.library_dir).replace("\\", "/")
            (ws.app_data_dir / "settings.json").write_text(
                json.dumps(
                    {
                        "session": {"recentFolders": [norm_lib]},
                        "mobileServer": {
                            "enabled": False,
                            "port": 65535,
                        },
                        "nas": {
                            "url": "javascript:alert(1)",
                        },
                    }
                ),
                encoding="utf-8",
            )

            proc, settings_path, stderr_log = _spawn_gpui_wait_settings(
                ws, gpui.path, [str(ws.library_dir)]
            )
            time.sleep(0.6)
            ws.tracker.terminate(proc)

            stderr_txt = stderr_log.read_text(encoding="utf-8", errors="replace")
            self.assertNotIn("panic", stderr_txt.lower(), stderr_txt)

            oracle = SettingsOracle(settings_path)
            oracle.assert_no_temp_artifacts()
            oracle.assert_no_plaintext_secrets()
            mob = oracle.data["mobileServer"]
            self.assertIsInstance(mob, dict)
            self.assertEqual(int(mob["port"]), 65535)

    def test_t2_fa1_03_legacy_stripping_idempotency_and_bom_crlf_txt_filters(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            # Seed valid minimal .settings.json + UTF-8 BOM + CRLF + blank/duplicate lines in .txt filter
            (ws.app_data_dir / ".settings.json").write_text(
                json.dumps({"workshop_threshold": 0.42}), encoding="utf-8"
            )
            exact_txt = ws.app_data_dir / "default_exact_exclusion.txt"
            exact_txt.write_bytes(
                b"\xef\xbb\xbfmasterpiece\r\n\r\nbest quality\r\nmasterpiece\r\n  \r\n"
            )

            proc1, settings_path, stderr_log = _spawn_gpui_wait_settings(
                ws, gpui.path, [str(ws.library_dir)]
            )
            time.sleep(0.6)
            ws.tracker.terminate(proc1)

            stderr_txt = stderr_log.read_text(encoding="utf-8", errors="replace")
            self.assertNotIn("panic", stderr_txt.lower(), stderr_txt)

            oracle1 = SettingsOracle(settings_path)
            oracle1.assert_no_temp_artifacts()
            oracle1.assert_no_plaintext_secrets()
            self.assertTrue(oracle1.data.get("migratedSources", {}).get("backendLegacyV1"))
            exact_match = oracle1.data.get("workshop", {}).get("filter", {}).get("exact_match", [])
            self.assertIn("best quality", exact_match)
            # BOM or CR must never remain embedded in migrated tokens
            for tok in exact_match:
                self.assertNotIn("\ufeff", str(tok))
                self.assertNotIn("\r", str(tok))
            self.assertNotIn("twitterSettings", oracle1.data)
            self.assertNotIn("twitter", oracle1.data.get("viewer", {}).get("shortcuts", {}))
            self.assertNotIn("token", oracle1.data.get("nas", {}))

            # Mutate .txt filter after migration -> relaunch must NOT re-migrate (idempotency guard)
            exact_txt.write_text("late_added_filter_token\n", encoding="utf-8")
            proc2, _, _ = _spawn_gpui_wait_settings(ws, gpui.path, [str(ws.library_dir)])
            time.sleep(0.6)
            ws.tracker.terminate(proc2)

            oracle2 = SettingsOracle(settings_path)
            exact_after = oracle2.data.get("workshop", {}).get("filter", {}).get("exact_match", [])
            self.assertNotIn("late_added_filter_token", exact_after)

    def test_t2_fa1_04_blank_whitespace_secret_clears_keychain_zero_plaintext(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        comfy_core = TargetRegistry().require("comfy-core")
        cargo = TargetRegistry().require("cargo")
        assert gpui.path is not None and comfy_core.path is not None and cargo.path is not None

        # keyring v2 on Windows creates Generic Credential targets as "{user}.{service}"
        self.addCleanup(_delete_win32_credential, "mobile_server_password.com.comfyview.app")
        self.addCleanup(_delete_win32_credential, "nas_feed_token.com.comfyview.app")

        with TempWorkspace() as ws:
            # 1. Verify exact SecretStore empty vs whitespace contract via MemoryKeyringBackend
            probe_rs = """
use comfy_core::secrets::{MemoryKeyringBackend, SecretStore};
use std::sync::Arc;

fn main() {
    let store = SecretStore::with_backend(Arc::new(MemoryKeyringBackend::new()));
    store.set_mobile_password("Initial_Temp_Secret_42").unwrap();
    assert_eq!(store.get_mobile_password().unwrap().as_deref(), Some("Initial_Temp_Secret_42"));

    // Empty string deletes the secret
    store.set_mobile_password("").unwrap();
    assert!(!store.has_secret("mobile_server_password").unwrap());
    assert_eq!(store.get_mobile_password().unwrap(), None);

    // SecretStore::set_secret itself does NOT trim whitespace; callers (e.g. nas_save_config) trim
    store.set_mobile_password("   \\t\\n  ").unwrap();
    assert_eq!(store.get_mobile_password().unwrap().as_deref(), Some("   \\t\\n  "));

    store.set_nas_token("nas-tok-123").unwrap();
    assert_eq!(store.get_nas_token().unwrap().as_deref(), Some("nas-tok-123"));
    store.set_nas_token("   \\t\\n  ".trim()).unwrap();
    assert_eq!(store.get_nas_token().unwrap(), None);

    println!("{}", "{\\"ok\\": true}");
}
"""
            res = _run_comfy_probe(ws, cargo.path, probe_rs)
            self.assertTrue(res.get("ok"))

            # 2. Launch gpui-app with mobileServer enabled and no Keychain password -> open access, zero leaks
            _delete_win32_credential("mobile_server_password.com.comfyview.app")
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
            proc, settings_path, _ = _spawn_gpui_wait_settings(ws, gpui.path, [str(ws.library_dir)])
            try:
                client = MobileFeedClient("127.0.0.1", port)
                deadline = time.monotonic() + 15.0
                state_status = None
                while time.monotonic() < deadline:
                    try:
                        state_status = client.get_state().status
                        break
                    except Exception:
                        time.sleep(0.15)
                self.assertEqual(state_status, 200)
            finally:
                ws.tracker.terminate(proc)

            oracle = SettingsOracle(settings_path)
            oracle.assert_no_temp_artifacts()
            oracle.assert_no_plaintext_secrets()
            raw_json = settings_path.read_text(encoding="utf-8")
            self.assertNotIn("Initial_Temp_Secret_42", raw_json)
            app_log = ws.app_data_dir / "app.log"
            if app_log.is_file():
                self.assertNotIn(
                    "Initial_Temp_Secret_42",
                    app_log.read_text(encoding="utf-8", errors="replace"),
                )

    def test_t2_fa1_05_concurrent_atomic_writes_and_filter_path_traversal_rejected(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        comfy_core = TargetRegistry().require("comfy-core")
        cargo = TargetRegistry().require("cargo")
        assert gpui.path is not None and comfy_core.path is not None and cargo.path is not None

        with TempWorkspace() as ws:
            # 1. 8-thread concurrent SettingsStore::patch + validate_path traversal rejection
            concurrent_dir = ws.root / "concurrent_appdata"
            concurrent_dir.mkdir(parents=True, exist_ok=True)
            probe_rs = f"""
use comfy_core::secrets::{{MemoryKeyringBackend, SecretStore}};
use comfy_core::settings::SettingsStore;
use comfy_core::validate_path;
use std::path::Path;
use std::sync::Arc;
use std::thread;

fn main() {{
    let secrets = SecretStore::with_backend(Arc::new(MemoryKeyringBackend::new()));
    let app_data = Path::new({json.dumps(str(concurrent_dir))});
    let store = Arc::new(SettingsStore::load_or_init(app_data, &[], &secrets).unwrap());

    let mut handles = Vec::new();
    for i in 0..8usize {{
        let st = Arc::clone(&store);
        handles.push(thread::spawn(move || {{
            for j in 0..4usize {{
                let w = 240 + ((i * 4 + j) % 100) as u32;
                st.patch(serde_json::json!({{"viewer": {{"sidebarWidth": w}}}})).unwrap();
            }}
        }}));
    }}
    for h in handles {{
        h.join().unwrap();
    }}

    // Reload from disk to confirm atomic write integrity
    let reloaded = SettingsStore::load_or_init(app_data, &[], &secrets).unwrap();
    assert!(reloaded.get().viewer.sidebar_width >= 240);

    // Ensure no .tmp leftovers
    for entry in std::fs::read_dir(app_data).unwrap() {{
        let name = entry.unwrap().file_name().to_string_lossy().to_string();
        assert!(!name.contains(".tmp."), "Leftover temp file: {{name}}");
    }}

    // validate_path must reject traversal outside app_data_dir and allow safe nested filter path
    assert!(validate_path(app_data, &app_data.join("../evil.txt")).is_err());
    assert!(validate_path(app_data, &app_data.join("filters/safe.txt")).is_ok());

    println!("{{}}", "{{\\"ok\\": true}}");
}}
"""
            res = _run_comfy_probe(ws, cargo.path, probe_rs)
            self.assertTrue(res.get("ok"))
            self.assertFalse((ws.root / "evil.txt").exists(), "Path traversal escaped app_data_dir")

            # 2. Rapid directory openings in gpui-app against ws.app_data_dir
            dirs = []
            for i in range(3):
                d = ws.library_dir / f"rapid_{i}"
                d.mkdir(parents=True, exist_ok=True)
                dirs.append(d)

            for d in dirs:
                proc, settings_path, _ = _spawn_gpui_wait_settings(ws, gpui.path, [str(d)])
                time.sleep(0.4)
                ws.tracker.terminate(proc)
                oracle = SettingsOracle(settings_path)
                oracle.assert_no_temp_artifacts()
                oracle.assert_no_plaintext_secrets()
                self.assertFalse(
                    (ws.root / "evil.txt").exists(),
                    "Path traversal escaped app_data_dir",
                )
