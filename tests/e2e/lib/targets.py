"""Opaque-box target discovery, override validation, and strict readiness checks.

100% Python 3.12 standard library.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Literal

from .workspace import VALID_AREAS, cargo_target_dir, repo_root

IS_WINDOWS = os.name == "nt"

TargetKind = Literal["binary", "script", "crate", "toolchain"]
TargetStatus = Literal["ready", "awaiting_build", "missing_toolchain", "archived"]


class TargetConfigError(RuntimeError):
    """Raised when a COMFYVIEW_E2E_* override is invalid or points to a missing path."""


class TargetNotReadyError(AssertionError):
    """Raised by TargetRegistry.require() when a target is not ready (never skips)."""


@dataclass(frozen=True)
class TargetInfo:
    name: str
    kind: TargetKind
    status: TargetStatus
    path: Path | None
    source: str
    detail: str
    areas: tuple[str, ...]
    build_hint: str

    def to_dict(self) -> dict[str, object]:
        data = asdict(self)
        data["path"] = str(self.path) if self.path is not None else None
        data["areas"] = list(self.areas)
        return data


@dataclass
class ProbeReport:
    repo_root: Path
    cargo_target_dir: Path
    targets: dict[str, TargetInfo]

    @property
    def ready_names(self) -> list[str]:
        return [k for k, v in self.targets.items() if v.status == "ready"]

    @property
    def awaiting_build_names(self) -> list[str]:
        return [k for k, v in self.targets.items() if v.status == "awaiting_build"]

    @property
    def missing_toolchain_names(self) -> list[str]:
        return [k for k, v in self.targets.items() if v.status == "missing_toolchain"]

    @property
    def archived_names(self) -> list[str]:
        return [k for k, v in self.targets.items() if v.status == "archived"]

    @property
    def core_toolchains_ready(self) -> bool:
        return all(
            self.targets.get(name) is not None
            and self.targets[name].status == "ready"
            for name in ("python", "cargo", "npx")
        )

    def per_area_summary(self) -> dict[str, dict[str, list[str]]]:
        summary: dict[str, dict[str, list[str]]] = {
            fa: {"ready": [], "awaiting": []} for fa in VALID_AREAS
        }
        for name, info in self.targets.items():
            for fa in info.areas:
                bucket = "ready" if info.status == "ready" else "awaiting"
                summary[fa][bucket].append(name)
        return summary

    def to_dict(self) -> dict[str, object]:
        return {
            "repo_root": str(self.repo_root),
            "cargo_target_dir": str(self.cargo_target_dir),
            "core_toolchains_ready": self.core_toolchains_ready,
            "counts": {
                "total": len(self.targets),
                "ready": len(self.ready_names),
                "awaiting_build": len(self.awaiting_build_names),
                "missing_toolchain": len(self.missing_toolchain_names),
                "archived": len(self.archived_names),
            },
            "targets": {k: v.to_dict() for k, v in self.targets.items()},
            "per_area": self.per_area_summary(),
        }


def _exe_name(stem: str) -> str:
    if IS_WINDOWS and not stem.lower().endswith(".exe"):
        return f"{stem}.exe"
    return stem


def _resolve_override_path(var_name: str, *, expect_dir: bool = False) -> Path | None:
    raw = os.environ.get(var_name, "").strip()
    if not raw:
        return None
    p = Path(raw)
    if p.exists():
        if expect_dir and not p.is_dir():
            raise TargetConfigError(f"{var_name}={raw!r} exists but is not a directory")
        if not expect_dir and p.is_dir():
            raise TargetConfigError(f"{var_name}={raw!r} is a directory, expected executable/file")
        return p.resolve()
    # Allow command names on PATH for toolchain overrides when not a path separator
    if not expect_dir and ("/" not in raw and "\\" not in raw):
        found = shutil.which(raw)
        if found:
            return Path(found).resolve()
    raise TargetConfigError(f"{var_name}={raw!r} does not exist")


def _run_version(cmd: list[str], *, cwd: Path | None = None) -> tuple[bool, str]:
    try:
        proc = subprocess.run(
            cmd,
            cwd=str(cwd) if cwd else None,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=15,
            check=False,
        )
    except (OSError, subprocess.SubprocessError) as exc:
        return False, str(exc)
    out = (proc.stdout or proc.stderr or "").strip().splitlines()
    first_line = out[0].strip() if out else ""
    return proc.returncode == 0, first_line or f"exit={proc.returncode}"


class TargetRegistry:
    """Discovers and validates all ComfyView E2E targets."""

    def __init__(self, root: Path | None = None) -> None:
        if root is not None:
            self.repo_root = root.resolve()
        else:
            env_root = _resolve_override_path("COMFYVIEW_E2E_ROOT", expect_dir=True)
            self.repo_root = env_root if env_root is not None else repo_root()

        env_target_dir = _resolve_override_path(
            "COMFYVIEW_E2E_CARGO_TARGET_DIR", expect_dir=True
        )
        self.cargo_target_dir = (
            env_target_dir
            if env_target_dir is not None
            else cargo_target_dir(self.repo_root)
        )
        self._cache: dict[str, TargetInfo] = {}

    @property
    def tools_dir(self) -> Path:
        override = _resolve_override_path("COMFYVIEW_E2E_TOOLS_DIR", expect_dir=True)
        if override is not None:
            return override
        env_tools = os.environ.get("COMFYVIEW_TOOLS_DIR", "").strip()
        if env_tools:
            p = Path(env_tools)
            if p.is_dir():
                return p.resolve()
        return (self.repo_root / "tools").resolve()

    def _discover_binary(
        self,
        *,
        name: str,
        bin_stem: str,
        env_var: str,
        manifest_rel: str,
        crate_dir_rel: str,
        areas: tuple[str, ...],
        build_hint: str,
        check_archived: bool = False,
    ) -> TargetInfo:
        override = _resolve_override_path(env_var, expect_dir=False)
        if override is not None:
            return TargetInfo(
                name=name,
                kind="binary",
                status="ready",
                path=override,
                source=f"env:{env_var}",
                detail=f"Override binary {override}",
                areas=areas,
                build_hint=build_hint,
            )

        manifest = self.repo_root / manifest_rel
        if check_archived and not manifest.exists():
            gpui_manifest = self.repo_root / "apps" / "comfyview-gpui" / "Cargo.toml"
            archived_dir = (self.repo_root / "archive" / "src-tauri").exists() or (
                self.repo_root / "experiments" / "src-tauri"
            ).exists()
            if gpui_manifest.exists() or archived_dir:
                return TargetInfo(
                    name=name,
                    kind="binary",
                    status="archived",
                    path=None,
                    source="none",
                    detail=f"{manifest_rel} absent after GPUI transition",
                    areas=areas,
                    build_hint=build_hint,
                )

        exe = _exe_name(bin_stem)
        candidates: list[tuple[str, Path]] = []
        seen_dirs: set[Path] = set()

        def _add_target_dir(source_tag: str, base_dir: Path) -> None:
            resolved_base = base_dir.resolve()
            if resolved_base in seen_dirs:
                return
            seen_dirs.add(resolved_base)
            for profile in ("debug", "release"):
                candidates.append((source_tag, resolved_base / profile / exe))

        _add_target_dir(
            self.cargo_target_dir.name or "target_test_e2e",
            self.cargo_target_dir,
        )
        _add_target_dir("target_test_e2e", self.repo_root / "target_test_e2e")
        _add_target_dir("target_test", self.repo_root / "target_test")
        _add_target_dir("target", self.repo_root / "target")
        crate_dir = self.repo_root / crate_dir_rel
        for target_name in ("target_test_e2e", "target_test", "target"):
            _add_target_dir("crate_target", crate_dir / target_name)

        for source_tag, cand in candidates:
            if cand.is_file():
                return TargetInfo(
                    name=name,
                    kind="binary",
                    status="ready",
                    path=cand.resolve(),
                    source=source_tag,
                    detail=f"Found built binary at {cand}",
                    areas=areas,
                    build_hint=build_hint,
                )

        detail = (
            f"Manifest {manifest_rel} exists, binary {exe} not built"
            if manifest.exists()
            else f"Target manifest {manifest_rel} does not exist yet"
        )
        return TargetInfo(
            name=name,
            kind="binary",
            status="awaiting_build",
            path=None,
            source="none",
            detail=detail,
            areas=areas,
            build_hint=build_hint,
        )

    def _discover_crate(
        self,
        *,
        name: str,
        manifest_rel: str,
        areas: tuple[str, ...],
        require_workspace: bool = False,
        build_hint: str,
    ) -> TargetInfo:
        manifest = self.repo_root / manifest_rel
        if manifest.is_file():
            if require_workspace:
                text = manifest.read_text(encoding="utf-8", errors="replace")
                if "[workspace]" not in text:
                    return TargetInfo(
                        name=name,
                        kind="crate",
                        status="awaiting_build",
                        path=manifest,
                        source="repo",
                        detail=f"{manifest_rel} exists without [workspace] section",
                        areas=areas,
                        build_hint=build_hint,
                    )
            return TargetInfo(
                name=name,
                kind="crate",
                status="ready",
                path=manifest.resolve(),
                source="repo",
                detail=f"Manifest present at {manifest_rel}",
                areas=areas,
                build_hint=build_hint,
            )
        return TargetInfo(
            name=name,
            kind="crate",
            status="awaiting_build",
            path=None,
            source="none",
            detail=f"Missing {manifest_rel}",
            areas=areas,
            build_hint=build_hint,
        )

    def _discover_python(self) -> TargetInfo:
        override = _resolve_override_path("COMFYVIEW_E2E_PYTHON", expect_dir=False)
        if override is not None:
            ok, ver = _run_version([str(override), "--version"])
            return TargetInfo(
                name="python",
                kind="toolchain",
                status="ready" if ok else "missing_toolchain",
                path=override,
                source="env:COMFYVIEW_E2E_PYTHON",
                detail=ver,
                areas=("FA7", "FA9"),
                build_hint="Set COMFYVIEW_E2E_PYTHON to a valid Python 3.12 executable",
            )

        env_py = os.environ.get("COMFYVIEW_PYTHON", "").strip()
        if env_py:
            p = Path(env_py)
            if p.is_file():
                ok, ver = _run_version([str(p), "--version"])
                if ok:
                    return TargetInfo(
                        name="python",
                        kind="toolchain",
                        status="ready",
                        path=p.resolve(),
                        source="env:COMFYVIEW_PYTHON",
                        detail=ver,
                        areas=("FA7", "FA9"),
                        build_hint="Install Python 3.12",
                    )

        tools = self.tools_dir
        rel_exec = Path("Scripts/python.exe") if IS_WINDOWS else Path("bin/python")
        venv_candidates = [
            tools / "v3" / ".venv" / rel_exec,
            tools / "v3" / "venv" / rel_exec,
            tools / ".venv" / rel_exec,
            tools / "venv" / rel_exec,
            self.repo_root / ".venv" / rel_exec,
            self.repo_root / "venv" / rel_exec,
        ]
        for cand in venv_candidates:
            if cand.is_file():
                ok, ver = _run_version([str(cand), "--version"])
                if ok:
                    return TargetInfo(
                        name="python",
                        kind="toolchain",
                        status="ready",
                        path=cand.resolve(),
                        source="repo",
                        detail=ver,
                        areas=("FA7", "FA9"),
                        build_hint="Install Python 3.12",
                    )

        cur = Path(sys.executable).resolve()
        ok, ver = _run_version([str(cur), "--version"])
        return TargetInfo(
            name="python",
            kind="toolchain",
            status="ready" if ok else "missing_toolchain",
            path=cur if ok else None,
            source="path",
            detail=ver,
            areas=("FA7", "FA9"),
            build_hint="Ensure Python 3.12 is available",
        )

    def _discover_script(
        self,
        *,
        name: str,
        rel_path: str,
        env_var: str | None,
        areas: tuple[str, ...],
        build_hint: str,
    ) -> TargetInfo:
        if env_var:
            override = _resolve_override_path(env_var, expect_dir=False)
            if override is not None:
                return TargetInfo(
                    name=name,
                    kind="script",
                    status="ready",
                    path=override,
                    source=f"env:{env_var}",
                    detail=f"Override script {override}",
                    areas=areas,
                    build_hint=build_hint,
                )
        script = (self.tools_dir / rel_path).resolve()
        if script.is_file():
            return TargetInfo(
                name=name,
                kind="script",
                status="ready",
                path=script,
                source="repo",
                detail=f"Script present at {script}",
                areas=areas,
                build_hint=build_hint,
            )
        return TargetInfo(
            name=name,
            kind="script",
            status="awaiting_build",
            path=None,
            source="none",
            detail=f"Missing {script}",
            areas=areas,
            build_hint=build_hint,
        )

    def _discover_cargo(self) -> TargetInfo:
        override = _resolve_override_path("COMFYVIEW_E2E_CARGO", expect_dir=False)
        if override is not None:
            ok, ver = _run_version([str(override), "--version"])
            return TargetInfo(
                name="cargo",
                kind="toolchain",
                status="ready" if ok else "missing_toolchain",
                path=override,
                source="env:COMFYVIEW_E2E_CARGO",
                detail=ver,
                areas=("FA9",),
                build_hint="Install Rust/Cargo toolchain",
            )
        found = shutil.which(_exe_name("cargo"))
        if not found:
            return TargetInfo(
                name="cargo",
                kind="toolchain",
                status="missing_toolchain",
                path=None,
                source="none",
                detail="cargo not found on PATH",
                areas=("FA9",),
                build_hint="Install Rust/Cargo toolchain",
            )
        ok, ver = _run_version([found, "--version"])
        return TargetInfo(
            name="cargo",
            kind="toolchain",
            status="ready" if ok else "missing_toolchain",
            path=Path(found).resolve(),
            source="path",
            detail=ver,
            areas=("FA9",),
            build_hint="Install Rust/Cargo toolchain",
        )

    def _discover_npx(self) -> TargetInfo:
        override = _resolve_override_path("COMFYVIEW_E2E_NPX", expect_dir=False)
        if override is not None:
            ok, ver = _run_version([str(override), "--version"])
            return TargetInfo(
                name="npx",
                kind="toolchain",
                status="ready" if ok else "missing_toolchain",
                path=override,
                source="env:COMFYVIEW_E2E_NPX",
                detail=ver,
                areas=("FA9",),
                build_hint="Install Node.js / npm",
            )
        cand = shutil.which("npx.cmd" if IS_WINDOWS else "npx") or shutil.which("npx")
        if not cand:
            return TargetInfo(
                name="npx",
                kind="toolchain",
                status="missing_toolchain",
                path=None,
                source="none",
                detail="npx not found on PATH",
                areas=("FA9",),
                build_hint="Install Node.js / npm",
            )
        ok, ver = _run_version([cand, "--version"])
        return TargetInfo(
            name="npx",
            kind="toolchain",
            status="ready" if ok else "missing_toolchain",
            path=Path(cand).resolve(),
            source="path",
            detail=ver,
            areas=("FA9",),
            build_hint="Install Node.js / npm",
        )

    def _discover_node_bin(self, tool_name: str, *, areas: tuple[str, ...]) -> TargetInfo:
        bin_name = f"{tool_name}.cmd" if IS_WINDOWS else tool_name
        local_bin = self.repo_root / "node_modules" / ".bin" / bin_name
        if local_bin.is_file():
            ok, ver = _run_version([str(local_bin), "--version"], cwd=self.repo_root)
            return TargetInfo(
                name=tool_name,
                kind="toolchain",
                status="ready" if ok else "missing_toolchain",
                path=local_bin.resolve(),
                source="repo",
                detail=ver,
                areas=areas,
                build_hint=f"Run npm ci in {self.repo_root}",
            )
        npx_info = self.get("npx")
        if npx_info.status == "ready" and npx_info.path is not None:
            ok, ver = _run_version(
                [str(npx_info.path), "--no-install", tool_name, "--version"],
                cwd=self.repo_root,
            )
            if ok:
                return TargetInfo(
                    name=tool_name,
                    kind="toolchain",
                    status="ready",
                    path=npx_info.path,
                    source="path",
                    detail=ver,
                    areas=areas,
                    build_hint=f"Run npm ci in {self.repo_root}",
                )
        return TargetInfo(
            name=tool_name,
            kind="toolchain",
            status="missing_toolchain",
            path=None,
            source="none",
            detail=f"{tool_name} not installed in node_modules/.bin",
            areas=areas,
            build_hint=f"Run npm ci in {self.repo_root}",
        )

    def _discover_browser(self) -> TargetInfo:
        override = _resolve_override_path("COMFYVIEW_E2E_BROWSER", expect_dir=False)
        if override is not None:
            return TargetInfo(
                name="browser",
                kind="toolchain",
                status="ready",
                path=override,
                source="env:COMFYVIEW_E2E_BROWSER",
                detail=f"Override browser {override}",
                areas=("FA8",),
                build_hint="Install Chrome or Microsoft Edge",
            )
        candidates: list[Path] = []
        if IS_WINDOWS:
            for env_key in ("PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"):
                base = os.environ.get(env_key, "")
                if base:
                    candidates.append(Path(base) / "Google/Chrome/Application/chrome.exe")
                    candidates.append(Path(base) / "Microsoft/Edge/Application/msedge.exe")
        for exe in ("google-chrome", "chromium", "chrome", "msedge"):
            found = shutil.which(exe)
            if found:
                candidates.append(Path(found))
        for cand in candidates:
            if cand.is_file():
                return TargetInfo(
                    name="browser",
                    kind="toolchain",
                    status="ready",
                    path=cand.resolve(),
                    source="path",
                    detail=f"System browser {cand}",
                    areas=("FA8",),
                    build_hint="Install Chrome or Microsoft Edge",
                )
        return TargetInfo(
            name="browser",
            kind="toolchain",
            status="missing_toolchain",
            path=None,
            source="none",
            detail="No system Chrome/Edge browser found",
            areas=("FA8",),
            build_hint="Install Chrome or Microsoft Edge or set COMFYVIEW_E2E_BROWSER",
        )

    def _build_target_info(self, name: str) -> TargetInfo:
        if name == "nas-feed":
            return self._discover_binary(
                name="nas-feed",
                bin_stem="nas-feed",
                env_var="COMFYVIEW_E2E_NAS_FEED_BIN",
                manifest_rel="nas-feed/Cargo.toml",
                crate_dir_rel="nas-feed",
                areas=("FA8",),
                build_hint=f"CARGO_TARGET_DIR={self.cargo_target_dir} cargo build --manifest-path nas-feed/Cargo.toml",
            )
        if name == "gpui-app":
            return self._discover_binary(
                name="gpui-app",
                bin_stem="comfyview-gpui",
                env_var="COMFYVIEW_E2E_GPUI_BIN",
                manifest_rel="apps/comfyview-gpui/Cargo.toml",
                crate_dir_rel="apps/comfyview-gpui",
                areas=VALID_AREAS,
                build_hint=f"CARGO_TARGET_DIR={self.cargo_target_dir} cargo build -p comfyview-gpui",
            )
        if name == "src-tauri":
            return self._discover_binary(
                name="src-tauri",
                bin_stem="comfy-view",
                env_var="COMFYVIEW_E2E_TAURI_BIN",
                manifest_rel="src-tauri/Cargo.toml",
                crate_dir_rel="src-tauri",
                areas=("FA1", "FA2", "FA3", "FA4", "FA9"),
                build_hint=f"CARGO_TARGET_DIR={self.cargo_target_dir} cargo build --manifest-path src-tauri/Cargo.toml",
                check_archived=True,
            )
        if name == "mobile-bench":
            return self._discover_binary(
                name="mobile-bench",
                bin_stem="mobile-bench",
                env_var="COMFYVIEW_E2E_MOBILE_BENCH_BIN",
                manifest_rel="src-tauri/Cargo.toml",
                crate_dir_rel="src-tauri",
                areas=("FA8",),
                build_hint=f"CARGO_TARGET_DIR={self.cargo_target_dir} cargo build --manifest-path src-tauri/Cargo.toml --bin mobile-bench",
                check_archived=True,
            )
        if name == "cargo-workspace":
            return self._discover_crate(
                name="cargo-workspace",
                manifest_rel="Cargo.toml",
                areas=("FA9",),
                require_workspace=True,
                build_hint="Create root Cargo.toml workspace (Milestone M0)",
            )
        if name == "comfy-core":
            return self._discover_crate(
                name="comfy-core",
                manifest_rel="crates/comfy-core/Cargo.toml",
                areas=("FA1", "FA2", "FA3", "FA4"),
                build_hint="Implement crates/comfy-core (Milestone M1.1)",
            )
        if name == "prompt-engine":
            return self._discover_crate(
                name="prompt-engine",
                manifest_rel="crates/prompt-engine/Cargo.toml",
                areas=("FA5", "FA6", "FA7"),
                build_hint="Implement crates/prompt-engine (Milestone M1.2)",
            )
        if name == "mobile-core":
            return self._discover_crate(
                name="mobile-core",
                manifest_rel="crates/mobile-core/Cargo.toml",
                areas=("FA8",),
                build_hint="Extract crates/mobile-core (Milestone M1.3)",
            )
        if name == "ml-worker":
            return self._discover_script(
                name="ml-worker",
                rel_path="v3/ml_worker.py",
                env_var="COMFYVIEW_E2E_ML_WORKER",
                areas=("FA7",),
                build_hint="Implement tools/v3/ml_worker.py (Milestone M1.2)",
            )
        if name == "v3-produce":
            return self._discover_script(
                name="v3-produce",
                rel_path="v3/produce.py",
                env_var=None,
                areas=("FA7",),
                build_hint="Ensure tools/v3/produce.py exists",
            )
        if name == "v3-comfy-send":
            return self._discover_script(
                name="v3-comfy-send",
                rel_path="v3/comfy_send.py",
                env_var=None,
                areas=("FA7",),
                build_hint="Ensure tools/v3/comfy_send.py exists",
            )
        if name == "v3-lora-retrain":
            return self._discover_script(
                name="v3-lora-retrain",
                rel_path="v3/lora_retrain.py",
                env_var=None,
                areas=("FA7",),
                build_hint="Ensure tools/v3/lora_retrain.py exists",
            )
        if name == "cargo":
            return self._discover_cargo()
        if name == "npx":
            return self._discover_npx()
        if name == "vitest":
            return self._discover_node_bin("vitest", areas=("FA9",))
        if name == "tsc":
            return self._discover_node_bin("tsc", areas=("FA9",))
        if name == "python":
            return self._discover_python()
        if name == "browser":
            return self._discover_browser()
        raise KeyError(f"Unknown E2E target: {name!r}")

    ALL_TARGETS: tuple[str, ...] = (
        "nas-feed",
        "gpui-app",
        "src-tauri",
        "mobile-bench",
        "cargo-workspace",
        "comfy-core",
        "prompt-engine",
        "mobile-core",
        "ml-worker",
        "v3-produce",
        "v3-comfy-send",
        "v3-lora-retrain",
        "cargo",
        "npx",
        "vitest",
        "tsc",
        "python",
        "browser",
    )

    def get(self, name: str, *, refresh: bool = False) -> TargetInfo:
        if refresh or name not in self._cache:
            self._cache[name] = self._build_target_info(name)
        return self._cache[name]

    def require(self, name: str) -> TargetInfo:
        info = self.get(name)
        if info.status != "ready":
            raise TargetNotReadyError(
                f"[{info.name}] status={info.status}: {info.detail}. Hint: {info.build_hint}"
            )
        return info

    def probe_all(self, *, refresh: bool = True) -> ProbeReport:
        # Validate optional tools_dir override even if scripts are probed individually
        _ = self.tools_dir
        results: dict[str, TargetInfo] = {}
        for name in self.ALL_TARGETS:
            results[name] = self.get(name, refresh=refresh)
        return ProbeReport(
            repo_root=self.repo_root,
            cargo_target_dir=self.cargo_target_dir,
            targets=results,
        )

    def child_env(self, extra: dict[str, str] | None = None) -> dict[str, str]:
        env = os.environ.copy()
        env["CARGO_TARGET_DIR"] = str(self.cargo_target_dir)
        if not env.get("SCCACHE_SERVER_PORT", "").strip():
            env["SCCACHE_SERVER_PORT"] = "4231"
        env["PYTHONUTF8"] = "1"
        env["PYTHONIOENCODING"] = "utf-8"
        env["COMFYVIEW_TOOLS_DIR"] = str(self.tools_dir)
        py = self.get("python")
        if py.path is not None:
            env["COMFYVIEW_PYTHON"] = str(py.path)
        if extra:
            for k, v in extra.items():
                env[str(k)] = str(v)
        return env
