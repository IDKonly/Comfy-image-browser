"""Isolated temporary workspace, ephemeral port allocation, and E2E test tagging.

100% Python 3.12 standard library.
"""

from __future__ import annotations

import os
import shutil
import socket
import stat
import tempfile
import time
import unittest
from pathlib import Path
from typing import Any, Callable, Iterable, TypeVar

from .process_utils import ProcessTracker

VALID_AREAS: tuple[str, ...] = tuple(f"FA{i}" for i in range(1, 10))
VALID_TIERS: tuple[int, ...] = (1, 2, 3, 4)

_F = TypeVar("_F")


def repo_root() -> Path:
    """Return the ComfyView repository root (3 levels above tests/e2e/lib/workspace.py)."""
    override = os.environ.get("COMFYVIEW_E2E_ROOT", "").strip()
    if override:
        return Path(override).resolve()
    return Path(__file__).resolve().parents[3]


def cargo_target_dir(root: Path | None = None) -> Path:
    """Return the absolute CARGO_TARGET_DIR (<repo_root>/target_test_e2e by default)."""
    override = os.environ.get("COMFYVIEW_E2E_CARGO_TARGET_DIR", "").strip()
    if override:
        return Path(override).resolve()
    base = root if root is not None else repo_root()
    return (base / "target_test_e2e").resolve()


def _normalize_areas(area: str | Iterable[str]) -> tuple[str, ...]:
    if isinstance(area, str):
        parts = [p.strip().upper() for p in area.split(",") if p.strip()]
    else:
        parts = [str(p).strip().upper() for p in area if str(p).strip()]
    if not parts:
        raise ValueError("At least one feature area (FA1..FA9) must be provided")
    for p in parts:
        if p not in VALID_AREAS:
            raise ValueError(f"Invalid feature area {p!r}; expected one of {VALID_AREAS}")
    # Preserve order while deduplicating
    return tuple(dict.fromkeys(parts))


def e2e_test(
    *,
    tier: int,
    area: str | Iterable[str],
    test_id: str | None = None,
) -> Callable[[_F], _F]:
    """Tag a unittest.TestCase class or test method with E2E tier and feature area(s)."""
    if tier not in VALID_TIERS:
        raise ValueError(f"Invalid tier {tier!r}; expected one of {VALID_TIERS}")
    areas = _normalize_areas(area)

    def decorator(obj: _F) -> _F:
        setattr(obj, "_e2e_tier", tier)
        setattr(obj, "_e2e_areas", areas)
        if test_id is not None:
            setattr(obj, "_e2e_id", test_id)
        return obj

    return decorator


def get_test_metadata(
    test: unittest.TestCase,
) -> tuple[int | None, tuple[str, ...], str]:
    """Extract (tier, areas, test_id) from a unittest.TestCase instance."""
    parent = getattr(test, "test_case", None)
    sub_desc_fn = getattr(test, "_subDescription", None)
    if isinstance(parent, unittest.TestCase) and callable(sub_desc_fn):
        tier, areas, parent_id = get_test_metadata(parent)
        sub_desc = sub_desc_fn()
        full_id = f"{parent_id} {sub_desc}".strip() if sub_desc else test.id()
        return tier, areas, full_id

    method_name = getattr(test, "_testMethodName", None)
    method = getattr(test, method_name, None) if method_name else None

    tier = getattr(method, "_e2e_tier", None)
    if tier is None:
        tier = getattr(type(test), "_e2e_tier", None)

    areas = getattr(method, "_e2e_areas", None)
    if areas is None:
        areas = getattr(type(test), "_e2e_areas", ())

    custom_id = getattr(method, "_e2e_id", None)
    full_id = custom_id or test.id()
    return tier, tuple(areas), full_id


def alloc_port(host: str = "127.0.0.1") -> int:
    """Allocate a single ephemeral TCP port on loopback."""
    return alloc_ports(1, host=host)[0]


def alloc_ports(count: int, host: str = "127.0.0.1") -> list[int]:
    """Allocate `count` distinct ephemeral TCP ports simultaneously."""
    if count <= 0:
        return []
    socks: list[socket.socket] = []
    ports: list[int] = []
    try:
        for _ in range(count):
            s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            s.bind((host, 0))
            ports.append(int(s.getsockname()[1]))
            socks.append(s)
    finally:
        for s in socks:
            try:
                s.close()
            except OSError:
                pass
    return ports


def _handle_remove_readonly(func: Any, path: str, exc_info: Any) -> None:
    try:
        os.chmod(path, stat.S_IWRITE | stat.S_IREAD)
    except OSError:
        pass
    func(path)


def rmtree_with_retry(path: Path, *, max_attempts: int = 7, initial_delay: float = 0.05) -> None:
    """Remove a directory tree with exponential retry for Windows file locks."""
    if not path.exists():
        return
    delay = initial_delay
    last_err: BaseException | None = None
    for attempt in range(max_attempts):
        try:
            shutil.rmtree(path, onexc=_handle_remove_readonly)
            return
        except OSError as exc:
            last_err = exc
            if attempt == max_attempts - 1:
                break
            time.sleep(delay)
            delay *= 2.0
    if last_err is not None and path.exists():
        raise last_err


class TempWorkspace:
    """Isolated temporary directory layout, env builder, and process tracker."""

    def __init__(
        self,
        *,
        prefix: str = "comfyview_e2e_",
        base_dir: Path | None = None,
        repo: Path | None = None,
        use_job_object: bool = True,
        verify_no_zombies: bool = True,
    ) -> None:
        env_tmp = os.environ.get("COMFYVIEW_E2E_TMP", "").strip()
        root_parent = base_dir or (Path(env_tmp) if env_tmp else Path(tempfile.gettempdir()))
        root_parent.mkdir(parents=True, exist_ok=True)

        self.repo_root = (repo or repo_root()).resolve()
        self.root = Path(tempfile.mkdtemp(prefix=prefix, dir=str(root_parent))).resolve()
        self.app_data_dir = self.root / "app_data_dir"
        self.local_app_data_dir = self.root / "local_app_data"
        self.user_profile_dir = self.root / "user_profile"
        self.library_dir = self.root / "library"
        self.nas_root_dir = self.root / "nas_root"
        self.output_dir = self.root / "output"
        self.temp_dir = self.root / "temp_dir"

        for d in (
            self.app_data_dir,
            self.local_app_data_dir,
            self.user_profile_dir,
            self.library_dir,
            self.nas_root_dir,
            self.output_dir,
            self.temp_dir,
        ):
            d.mkdir(parents=True, exist_ok=True)

        self.tracker = ProcessTracker(use_job_object=use_job_object)
        self._verify_no_zombies = verify_no_zombies
        self._cleaned = False

    def unicode_dir(
        self,
        rel_path: str = "한글_라이브러리/별빛 세트",
        *,
        base: str = "library",
    ) -> Path:
        """Create and return a Unicode/Korean subdirectory inside the workspace."""
        base_map = {
            "library": self.library_dir,
            "nas_root": self.nas_root_dir,
            "output": self.output_dir,
            "app_data": self.app_data_dir,
        }
        if base not in base_map:
            raise ValueError(f"Unknown base {base!r}; expected one of {tuple(base_map)}")
        target = base_map[base] / rel_path
        target.mkdir(parents=True, exist_ok=True)
        return target

    def env(
        self,
        extra: dict[str, str] | None = None,
        *,
        inherit: bool = True,
    ) -> dict[str, str]:
        """Build an isolated subprocess environment dictionary."""
        env_map: dict[str, str] = os.environ.copy() if inherit else {}
        env_map.update(
            {
                "APPDATA": str(self.app_data_dir),
                "LOCALAPPDATA": str(self.local_app_data_dir),
                "USERPROFILE": str(self.user_profile_dir),
                "HOME": str(self.user_profile_dir),
                "COMFYVIEW_APP_DATA_DIR": str(self.app_data_dir),
                "TMP": str(self.temp_dir),
                "TEMP": str(self.temp_dir),
                "TMPDIR": str(self.temp_dir),
                "CARGO_TARGET_DIR": str(cargo_target_dir(self.repo_root)),
                "PYTHONUTF8": "1",
                "PYTHONIOENCODING": "utf-8",
            }
        )
        if extra:
            for k, v in extra.items():
                env_map[str(k)] = str(v)
        return env_map

    def cargo_env(
        self,
        extra: dict[str, str] | None = None,
        *,
        inherit: bool = True,
    ) -> dict[str, str]:
        """Build a subprocess env for `cargo`/`sccache` using a persistent cargo .tmp dir."""
        env_map = self.env(inherit=inherit)
        for key in ("APPDATA", "LOCALAPPDATA", "USERPROFILE", "HOME", "SCCACHE_DIR"):
            val = os.environ.get(key, "").strip()
            if val:
                env_map[key] = val

        cargo_tmp = cargo_target_dir(self.repo_root) / ".tmp"
        cargo_tmp.mkdir(parents=True, exist_ok=True)
        cargo_tmp_str = str(cargo_tmp)
        env_map["TMP"] = cargo_tmp_str
        env_map["TEMP"] = cargo_tmp_str
        env_map["TMPDIR"] = cargo_tmp_str

        rustup_home = os.environ.get("RUSTUP_HOME", "").strip()
        if not rustup_home:
            default_rustup = Path.home() / ".rustup"
            if default_rustup.is_dir():
                rustup_home = str(default_rustup)
        if rustup_home:
            env_map["RUSTUP_HOME"] = rustup_home

        cargo_home = os.environ.get("CARGO_HOME", "").strip()
        if not cargo_home:
            default_cargo = Path.home() / ".cargo"
            if default_cargo.is_dir():
                cargo_home = str(default_cargo)
        if cargo_home:
            env_map["CARGO_HOME"] = cargo_home

        sccache_port = os.environ.get("SCCACHE_SERVER_PORT", "").strip() or "4231"
        env_map["SCCACHE_SERVER_PORT"] = sccache_port

        if extra:
            for k, v in extra.items():
                env_map[str(k)] = str(v)
        return env_map

    def spawn(
        self,
        cmd: list[str | Path] | tuple[str | Path, ...],
        *,
        cwd: str | Path | None = None,
        env: dict[str, str] | None = None,
        **kwargs: Any,
    ) -> Any:
        """Spawn a tracked subprocess inside this workspace's isolated env."""
        return self.tracker.spawn(
            cmd,
            cwd=cwd or self.repo_root,
            env=env if env is not None else self.env(),
            **kwargs,
        )

    def cleanup(self) -> None:
        if self._cleaned:
            return
        self._cleaned = True
        primary_exc: BaseException | None = None
        try:
            self.tracker.terminate_all(timeout=5.0)
            if self._verify_no_zombies:
                self.tracker.assert_no_zombies(timeout=3.0)
        except BaseException as exc:
            primary_exc = exc
            raise
        finally:
            try:
                rmtree_with_retry(self.root)
            except OSError:
                if primary_exc is None:
                    raise

    def __enter__(self) -> TempWorkspace:
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.cleanup()
